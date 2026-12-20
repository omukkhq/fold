-- A goal and each of its milestone keys keep their numbers even across versions that omit the key.
CREATE TABLE goals (
    id INTEGER PRIMARY KEY,
    number INTEGER NOT NULL UNIQUE CONSTRAINT goals_number_range CHECK (number BETWEEN 1 AND 4294967295),
    owner TEXT NOT NULL CONSTRAINT goals_owner_present CHECK (trim(owner) <> ''),
    created_at INTEGER NOT NULL
);

CREATE TABLE milestones (
    id INTEGER PRIMARY KEY,
    number INTEGER NOT NULL UNIQUE CONSTRAINT milestones_number_range CHECK (number BETWEEN 1 AND 4294967295),
    goal_id INTEGER NOT NULL REFERENCES goals (id),
    key TEXT NOT NULL CONSTRAINT milestones_key_valid CHECK (
        length(key) BETWEEN 1 AND 64 AND key GLOB '[A-Za-z]*' AND key NOT GLOB '*[^A-Za-z0-9_-]*' AND instr(key, char(0)) = 0
    ),
    created_at INTEGER NOT NULL,
    UNIQUE (goal_id, key)
);

-- A version is also the receipt of the command that wrote it. Versions start at one with no gaps, so the predecessor of a revision is exactly version - 1.
CREATE TABLE goal_versions (
    goal_id INTEGER NOT NULL REFERENCES goals (id),
    version INTEGER NOT NULL CONSTRAINT goal_versions_version_range CHECK (version BETWEEN 1 AND 4294967295),
    outcome TEXT NOT NULL CONSTRAINT goal_versions_outcome_present CHECK (trim(outcome, char(9, 10, 11, 12, 13, 32)) <> ''),
    rationale TEXT NOT NULL,
    planning TEXT NOT NULL DEFAULT 'plan_by_plan' CONSTRAINT goal_versions_planning_values CHECK (planning = 'plan_by_plan'),
    created_by TEXT NOT NULL CONSTRAINT goal_versions_actor_present CHECK (trim(created_by) <> ''),
    created_at INTEGER NOT NULL,
    request_key TEXT NOT NULL CONSTRAINT goal_versions_request_key_valid CHECK (
        length(request_key) BETWEEN 1 AND 128 AND request_key = trim(request_key) AND instr(request_key, char(0)) = 0
        AND request_key NOT GLOB ('*[' || char(1) || '-' || char(31, 127) || '-' || char(159) || ']*')
    ),
    PRIMARY KEY (goal_id, version),
    UNIQUE (created_by, request_key)
);

CREATE TRIGGER goal_versions_successor BEFORE INSERT ON goal_versions
WHEN NEW.version <> (SELECT COALESCE(MAX(version), 0) + 1 FROM goal_versions WHERE goal_id = NEW.goal_id)
BEGIN
    SELECT RAISE(ABORT, 'goal_versions_successor');
END;

CREATE TRIGGER goal_versions_first_owner BEFORE INSERT ON goal_versions
WHEN NEW.version = 1 AND NEW.created_by <> (SELECT owner FROM goals WHERE id = NEW.goal_id)
BEGIN
    SELECT RAISE(ABORT, 'goal_versions_first_owner');
END;

-- The writer inserts the version last. Deferred foreign keys require its children to have a version at commit, and the sealed triggers prevent even a new child from changing an existing draft.
CREATE TABLE goal_boundaries (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    section TEXT NOT NULL CONSTRAINT goal_boundaries_section_values CHECK (section IN ('constraint', 'exclusion')),
    position INTEGER NOT NULL CONSTRAINT goal_boundaries_position_positive CHECK (position >= 1),
    text TEXT NOT NULL,
    PRIMARY KEY (goal_id, version, section, position),
    FOREIGN KEY (goal_id, version) REFERENCES goal_versions (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE goal_criteria (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    key TEXT NOT NULL CONSTRAINT goal_criteria_key_valid CHECK (
        length(key) BETWEEN 1 AND 64 AND key GLOB '[A-Za-z]*' AND key NOT GLOB '*[^A-Za-z0-9_-]*' AND instr(key, char(0)) = 0
    ),
    position INTEGER NOT NULL CONSTRAINT goal_criteria_position_positive CHECK (position >= 1),
    required INTEGER NOT NULL CONSTRAINT goal_criteria_required_flag CHECK (required IN (0, 1)),
    proof TEXT NOT NULL CONSTRAINT goal_criteria_proof_values CHECK (proof IN ('check', 'flow', 'human')),
    expect TEXT NOT NULL CONSTRAINT goal_criteria_expect_present CHECK (trim(expect, char(9, 10, 11, 12, 13, 32)) <> ''),
    target TEXT NOT NULL,
    PRIMARY KEY (goal_id, version, key),
    UNIQUE (goal_id, version, position),
    FOREIGN KEY (goal_id, version) REFERENCES goal_versions (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE milestone_versions (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    key TEXT NOT NULL,
    position INTEGER NOT NULL CONSTRAINT milestone_versions_position_positive CHECK (position >= 1),
    outcome TEXT NOT NULL CONSTRAINT milestone_versions_outcome_present CHECK (trim(outcome, char(9, 10, 11, 12, 13, 32)) <> ''),
    PRIMARY KEY (goal_id, version, key),
    UNIQUE (goal_id, version, position),
    FOREIGN KEY (goal_id, key) REFERENCES milestones (goal_id, key),
    FOREIGN KEY (goal_id, version) REFERENCES goal_versions (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

CREATE INDEX milestone_versions_by_key ON milestone_versions (goal_id, key, version);

-- Both ends of every link must exist in the same version of the same goal. Position is presentation order, not a dependency.
CREATE TABLE milestone_criteria (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    milestone_key TEXT NOT NULL,
    position INTEGER NOT NULL CONSTRAINT milestone_criteria_position_positive CHECK (position >= 1),
    criterion_key TEXT NOT NULL,
    PRIMARY KEY (goal_id, version, milestone_key, position),
    UNIQUE (goal_id, version, milestone_key, criterion_key),
    FOREIGN KEY (goal_id, version, milestone_key) REFERENCES milestone_versions (goal_id, version, key),
    FOREIGN KEY (goal_id, version, criterion_key) REFERENCES goal_criteria (goal_id, version, key)
);

CREATE TABLE milestone_needs (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    milestone_key TEXT NOT NULL,
    position INTEGER NOT NULL CONSTRAINT milestone_needs_position_positive CHECK (position >= 1),
    needs_key TEXT NOT NULL,
    CONSTRAINT milestone_needs_no_self_edge CHECK (milestone_key <> needs_key),
    PRIMARY KEY (goal_id, version, milestone_key, position),
    UNIQUE (goal_id, version, milestone_key, needs_key),
    FOREIGN KEY (goal_id, version, milestone_key) REFERENCES milestone_versions (goal_id, version, key),
    FOREIGN KEY (goal_id, version, needs_key) REFERENCES milestone_versions (goal_id, version, key)
);

CREATE TRIGGER milestone_needs_acyclic BEFORE INSERT ON milestone_needs
WHEN EXISTS (
    WITH RECURSIVE prerequisites (key) AS (
        SELECT needs_key FROM milestone_needs
        WHERE goal_id = NEW.goal_id AND version = NEW.version AND milestone_key = NEW.needs_key
        UNION
        SELECT n.needs_key FROM prerequisites p JOIN milestone_needs n ON n.milestone_key = p.key
        WHERE n.goal_id = NEW.goal_id AND n.version = NEW.version
    )
    SELECT 1 FROM prerequisites WHERE key = NEW.milestone_key
)
BEGIN
    SELECT RAISE(ABORT, 'milestone_needs_acyclic');
END;

CREATE TRIGGER goal_boundaries_sealed BEFORE INSERT ON goal_boundaries
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'goal_boundaries_sealed');
END;

CREATE TRIGGER goal_criteria_sealed BEFORE INSERT ON goal_criteria
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'goal_criteria_sealed');
END;

CREATE TRIGGER milestone_versions_sealed BEFORE INSERT ON milestone_versions
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'milestone_versions_sealed');
END;

CREATE TRIGGER milestone_criteria_sealed BEFORE INSERT ON milestone_criteria
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'milestone_criteria_sealed');
END;

CREATE TRIGGER milestone_needs_sealed BEFORE INSERT ON milestone_needs
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'milestone_needs_sealed');
END;

CREATE TRIGGER goals_no_update BEFORE UPDATE ON goals
BEGIN
    SELECT RAISE(ABORT, 'goals is append-only');
END;

CREATE TRIGGER goals_no_delete BEFORE DELETE ON goals
BEGIN
    SELECT RAISE(ABORT, 'goals is append-only');
END;

CREATE TRIGGER milestones_no_update BEFORE UPDATE ON milestones
BEGIN
    SELECT RAISE(ABORT, 'milestones is append-only');
END;

CREATE TRIGGER milestones_no_delete BEFORE DELETE ON milestones
BEGIN
    SELECT RAISE(ABORT, 'milestones is append-only');
END;

CREATE TRIGGER goal_versions_no_update BEFORE UPDATE ON goal_versions
BEGIN
    SELECT RAISE(ABORT, 'goal_versions is append-only');
END;

CREATE TRIGGER goal_versions_no_delete BEFORE DELETE ON goal_versions
BEGIN
    SELECT RAISE(ABORT, 'goal_versions is append-only');
END;

CREATE TRIGGER goal_boundaries_no_update BEFORE UPDATE ON goal_boundaries
BEGIN
    SELECT RAISE(ABORT, 'goal_boundaries is append-only');
END;

CREATE TRIGGER goal_boundaries_no_delete BEFORE DELETE ON goal_boundaries
BEGIN
    SELECT RAISE(ABORT, 'goal_boundaries is append-only');
END;

CREATE TRIGGER goal_criteria_no_update BEFORE UPDATE ON goal_criteria
BEGIN
    SELECT RAISE(ABORT, 'goal_criteria is append-only');
END;

CREATE TRIGGER goal_criteria_no_delete BEFORE DELETE ON goal_criteria
BEGIN
    SELECT RAISE(ABORT, 'goal_criteria is append-only');
END;

CREATE TRIGGER milestone_versions_no_update BEFORE UPDATE ON milestone_versions
BEGIN
    SELECT RAISE(ABORT, 'milestone_versions is append-only');
END;

CREATE TRIGGER milestone_versions_no_delete BEFORE DELETE ON milestone_versions
BEGIN
    SELECT RAISE(ABORT, 'milestone_versions is append-only');
END;

CREATE TRIGGER milestone_criteria_no_update BEFORE UPDATE ON milestone_criteria
BEGIN
    SELECT RAISE(ABORT, 'milestone_criteria is append-only');
END;

CREATE TRIGGER milestone_criteria_no_delete BEFORE DELETE ON milestone_criteria
BEGIN
    SELECT RAISE(ABORT, 'milestone_criteria is append-only');
END;

CREATE TRIGGER milestone_needs_no_update BEFORE UPDATE ON milestone_needs
BEGIN
    SELECT RAISE(ABORT, 'milestone_needs is append-only');
END;

CREATE TRIGGER milestone_needs_no_delete BEFORE DELETE ON milestone_needs
BEGIN
    SELECT RAISE(ABORT, 'milestone_needs is append-only');
END;
