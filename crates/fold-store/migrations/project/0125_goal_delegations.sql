-- A goal version proposes bounded planning exactly when it has a goal_delegations row; goal_versions.planning keeps its stored default, and readers derive the planning mode from this table. The terms are sealed with the version: the writer inserts them, and their child sets, before the goal_versions row, as for the other parts of a draft. The digest names the exact terms a person grants, so a grant of changed terms cannot pass for a grant of these.
CREATE TABLE goal_delegations (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    digest TEXT NOT NULL CONSTRAINT goal_delegations_digest_hex CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    encoding INTEGER NOT NULL CONSTRAINT goal_delegations_encoding_known CHECK (encoding = 1),
    op_publish INTEGER NOT NULL CONSTRAINT goal_delegations_op_publish_flag CHECK (op_publish IN (0, 1)),
    op_split INTEGER NOT NULL CONSTRAINT goal_delegations_op_split_flag CHECK (op_split IN (0, 1)),
    op_order INTEGER NOT NULL CONSTRAINT goal_delegations_op_order_flag CHECK (op_order IN (0, 1)),
    op_add_prerequisite INTEGER NOT NULL CONSTRAINT goal_delegations_op_add_prerequisite_flag CHECK (op_add_prerequisite IN (0, 1)),
    op_retry INTEGER NOT NULL CONSTRAINT goal_delegations_op_retry_flag CHECK (op_retry IN (0, 1)),
    allow_main_approves INTEGER NOT NULL CONSTRAINT goal_delegations_main_approves_flag CHECK (allow_main_approves IN (0, 1)),
    max_tasks_per_revision INTEGER NOT NULL CONSTRAINT goal_delegations_task_limit CHECK (max_tasks_per_revision BETWEEN 1 AND 100),
    max_revisions INTEGER NOT NULL CONSTRAINT goal_delegations_revision_limit CHECK (max_revisions BETWEEN 1 AND 1000),
    max_retries INTEGER NOT NULL CONSTRAINT goal_delegations_retry_limit CHECK (max_retries BETWEEN 0 AND 20),
    expires_at INTEGER,
    CONSTRAINT goal_delegations_some_operation CHECK (op_publish + op_split + op_order + op_add_prerequisite + op_retry >= 1),
    PRIMARY KEY (goal_id, version),
    FOREIGN KEY (goal_id, version) REFERENCES goal_versions (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE goal_delegation_areas (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    area TEXT NOT NULL CONSTRAINT goal_delegation_areas_name CHECK (
        length(area) BETWEEN 1 AND 32 AND area GLOB '[a-z0-9]*' AND area NOT GLOB '*[^a-z0-9_-]*'
    ),
    PRIMARY KEY (goal_id, version, area),
    FOREIGN KEY (goal_id, version) REFERENCES goal_delegations (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE goal_delegation_kinds (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    kind TEXT NOT NULL CONSTRAINT goal_delegation_kinds_values CHECK (kind IN ('proposal', 'no_proposal', 'human')),
    PRIMARY KEY (goal_id, version, kind),
    FOREIGN KEY (goal_id, version) REFERENCES goal_delegations (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

-- An empty set permits no model override on a delegated task.
CREATE TABLE goal_delegation_models (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    model TEXT NOT NULL CONSTRAINT goal_delegation_models_present CHECK (
        trim(model) <> '' AND length(CAST(model AS BLOB)) <= 128 AND instr(model, char(0)) = 0
    ),
    PRIMARY KEY (goal_id, version, model),
    FOREIGN KEY (goal_id, version) REFERENCES goal_delegations (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

-- Each delegated task in one of these areas must carry a human review mark.
CREATE TABLE goal_delegation_review_areas (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    area TEXT NOT NULL CONSTRAINT goal_delegation_review_areas_name CHECK (
        length(area) BETWEEN 1 AND 32 AND area GLOB '[a-z0-9]*' AND area NOT GLOB '*[^a-z0-9_-]*'
    ),
    PRIMARY KEY (goal_id, version, area),
    FOREIGN KEY (goal_id, version) REFERENCES goal_delegations (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

-- A grant is a person's typed approval of these exact terms, written with or after the approval of the version.
CREATE TABLE goal_delegation_grants (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    digest TEXT NOT NULL,
    granted_by TEXT NOT NULL CONSTRAINT goal_delegation_grants_human CHECK (granted_by GLOB 'human:?*' AND trim(substr(granted_by, 7)) <> ''),
    created_at INTEGER NOT NULL,
    goal_action TEXT NOT NULL DEFAULT 'approve' CONSTRAINT goal_delegation_grants_approved_only CHECK (goal_action = 'approve'),
    PRIMARY KEY (goal_id, version),
    FOREIGN KEY (goal_id, version) REFERENCES goal_delegations (goal_id, version),
    FOREIGN KEY (goal_id, version, goal_action) REFERENCES goal_decisions (goal_id, version, action) DEFERRABLE INITIALLY DEFERRED
);

-- A revocation stops new delegated writes. It changes no task, claim or candidate.
CREATE TABLE goal_delegation_revocations (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    revoked_by TEXT NOT NULL CONSTRAINT goal_delegation_revocations_human CHECK (revoked_by GLOB 'human:?*' AND trim(substr(revoked_by, 7)) <> ''),
    reason TEXT NOT NULL CONSTRAINT goal_delegation_revocations_reason CHECK (
        trim(reason, char(9, 10, 11, 12, 13, 32)) <> '' AND instr(reason, char(0)) = 0 AND length(reason) <= 1000
    ),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (goal_id, version),
    FOREIGN KEY (goal_id, version) REFERENCES goal_delegation_grants (goal_id, version)
);

CREATE TRIGGER goal_delegations_sealed BEFORE INSERT ON goal_delegations
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'goal_delegations_sealed');
END;

CREATE TRIGGER goal_delegation_areas_sealed BEFORE INSERT ON goal_delegation_areas
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_areas_sealed');
END;

CREATE TRIGGER goal_delegation_kinds_sealed BEFORE INSERT ON goal_delegation_kinds
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_kinds_sealed');
END;

CREATE TRIGGER goal_delegation_models_sealed BEFORE INSERT ON goal_delegation_models
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_models_sealed');
END;

CREATE TRIGGER goal_delegation_review_areas_sealed BEFORE INSERT ON goal_delegation_review_areas
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_review_areas_sealed');
END;

CREATE TRIGGER goal_delegation_grants_digest BEFORE INSERT ON goal_delegation_grants
WHEN NEW.digest IS NOT (SELECT digest FROM goal_delegations WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_grants_digest');
END;

-- A delegation ends when a newer version is approved, so only the active version takes a grant.
CREATE TRIGGER goal_delegation_grants_active BEFORE INSERT ON goal_delegation_grants
WHEN NEW.version IS NOT (SELECT MAX(version) FROM goal_decisions WHERE goal_id = NEW.goal_id AND action = 'approve')
    OR EXISTS (
        SELECT 1 FROM goal_delegations WHERE goal_id = NEW.goal_id AND version = NEW.version
          AND expires_at IS NOT NULL AND expires_at <= NEW.created_at
    )
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_grants_active');
END;

CREATE TRIGGER goal_delegation_revocations_active BEFORE INSERT ON goal_delegation_revocations
WHEN NEW.version IS NOT (SELECT MAX(version) FROM goal_decisions WHERE goal_id = NEW.goal_id AND action = 'approve')
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_revocations_active');
END;

CREATE TRIGGER goal_delegations_no_update BEFORE UPDATE ON goal_delegations
BEGIN
    SELECT RAISE(ABORT, 'goal_delegations is append-only');
END;

CREATE TRIGGER goal_delegations_no_delete BEFORE DELETE ON goal_delegations
BEGIN
    SELECT RAISE(ABORT, 'goal_delegations is append-only');
END;

CREATE TRIGGER goal_delegation_areas_no_update BEFORE UPDATE ON goal_delegation_areas
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_areas is append-only');
END;

CREATE TRIGGER goal_delegation_areas_no_delete BEFORE DELETE ON goal_delegation_areas
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_areas is append-only');
END;

CREATE TRIGGER goal_delegation_kinds_no_update BEFORE UPDATE ON goal_delegation_kinds
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_kinds is append-only');
END;

CREATE TRIGGER goal_delegation_kinds_no_delete BEFORE DELETE ON goal_delegation_kinds
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_kinds is append-only');
END;

CREATE TRIGGER goal_delegation_models_no_update BEFORE UPDATE ON goal_delegation_models
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_models is append-only');
END;

CREATE TRIGGER goal_delegation_models_no_delete BEFORE DELETE ON goal_delegation_models
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_models is append-only');
END;

CREATE TRIGGER goal_delegation_review_areas_no_update BEFORE UPDATE ON goal_delegation_review_areas
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_review_areas is append-only');
END;

CREATE TRIGGER goal_delegation_review_areas_no_delete BEFORE DELETE ON goal_delegation_review_areas
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_review_areas is append-only');
END;

CREATE TRIGGER goal_delegation_grants_no_update BEFORE UPDATE ON goal_delegation_grants
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_grants is append-only');
END;

CREATE TRIGGER goal_delegation_grants_no_delete BEFORE DELETE ON goal_delegation_grants
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_grants is append-only');
END;

CREATE TRIGGER goal_delegation_revocations_no_update BEFORE UPDATE ON goal_delegation_revocations
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_revocations is append-only');
END;

CREATE TRIGGER goal_delegation_revocations_no_delete BEFORE DELETE ON goal_delegation_revocations
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_revocations is append-only');
END;
