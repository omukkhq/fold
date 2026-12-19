-- Reusable knowledge: an observation an agent records from evidence, or a project rule an agent proposes. An entry never changes; a correction is a newer entry that supersedes it, so its origin and history stay readable. Each entry holds in one scope, names at least one source of its evidence, and applies from one revision of main.
CREATE TABLE knowledge_entries (
    id INTEGER PRIMARY KEY,
    number INTEGER NOT NULL UNIQUE CHECK (number BETWEEN 1 AND 4294967295),
    kind TEXT NOT NULL CHECK (kind IN ('observation', 'rule')),
    title TEXT NOT NULL CHECK (length(title) BETWEEN 1 AND 200 AND trim(title) <> ''),
    body TEXT NOT NULL CHECK (length(body) BETWEEN 1 AND 4000 AND trim(body) <> ''),
    scope TEXT NOT NULL CHECK (scope IN ('project', 'area', 'goal', 'milestone')),
    area_id INTEGER REFERENCES areas (id),
    goal_id INTEGER REFERENCES goals (id),
    milestone_id INTEGER REFERENCES milestones (id),
    -- The revision of main the entry applies from.
    revision_id INTEGER NOT NULL REFERENCES revisions (id),
    task_id INTEGER REFERENCES tasks (id),
    proposal_id INTEGER REFERENCES proposals (id),
    comment_id INTEGER REFERENCES review_comments (id),
    check_run_id INTEGER REFERENCES check_runs (id),
    -- The supporting test or review, as the recorder describes it.
    evidence TEXT CHECK (evidence IS NULL OR (length(evidence) BETWEEN 1 AND 2000 AND trim(evidence) <> '')),
    recorded_by TEXT NOT NULL CHECK (length(recorded_by) BETWEEN 1 AND 128),
    created_at INTEGER NOT NULL,
    CONSTRAINT knowledge_entries_scope_ref CHECK (
        (scope = 'project' AND area_id IS NULL AND goal_id IS NULL AND milestone_id IS NULL)
        OR (scope = 'area' AND area_id IS NOT NULL AND goal_id IS NULL AND milestone_id IS NULL)
        OR (scope = 'goal' AND goal_id IS NOT NULL AND area_id IS NULL AND milestone_id IS NULL)
        OR (scope = 'milestone' AND milestone_id IS NOT NULL AND area_id IS NULL AND goal_id IS NULL)
    ),
    CONSTRAINT knowledge_entries_source CHECK (
        task_id IS NOT NULL OR proposal_id IS NOT NULL OR comment_id IS NOT NULL OR check_run_id IS NOT NULL
    )
) STRICT;

CREATE TRIGGER knowledge_entries_no_update BEFORE UPDATE ON knowledge_entries
BEGIN
    SELECT RAISE(ABORT, 'knowledge_entries is append-only');
END;

CREATE TRIGGER knowledge_entries_no_delete BEFORE DELETE ON knowledge_entries
BEGIN
    SELECT RAISE(ABORT, 'knowledge_entries is append-only');
END;

-- The decisions on an entry, oldest first: a person verifies it at most once and ends it at most once, by a rejection, a retirement or a supersession; an agent's newer observation also supersedes an unverified observation of the same scope. The status of an entry is its newest decision, unverified without one.
CREATE TABLE knowledge_decisions (
    id INTEGER PRIMARY KEY,
    entry_id INTEGER NOT NULL REFERENCES knowledge_entries (id),
    action TEXT NOT NULL CHECK (action IN ('verify', 'reject', 'retire', 'supersede')),
    superseded_by_id INTEGER REFERENCES knowledge_entries (id),
    decided_by TEXT NOT NULL CHECK (length(decided_by) BETWEEN 1 AND 128),
    reason TEXT CHECK (reason IS NULL OR (length(reason) BETWEEN 1 AND 2000 AND trim(reason) <> '')),
    created_at INTEGER NOT NULL,
    CONSTRAINT knowledge_decisions_replacement CHECK ((action = 'supersede') = (superseded_by_id IS NOT NULL)),
    CONSTRAINT knowledge_decisions_not_itself CHECK (superseded_by_id IS NOT entry_id)
) STRICT;

CREATE INDEX knowledge_decisions_entry ON knowledge_decisions (entry_id, id);

CREATE UNIQUE INDEX knowledge_decisions_one_verify ON knowledge_decisions (entry_id) WHERE action = 'verify';

CREATE UNIQUE INDEX knowledge_decisions_one_end ON knowledge_decisions (entry_id) WHERE action <> 'verify';

CREATE TRIGGER knowledge_decisions_no_update BEFORE UPDATE ON knowledge_decisions
BEGIN
    SELECT RAISE(ABORT, 'knowledge_decisions is append-only');
END;

CREATE TRIGGER knowledge_decisions_no_delete BEFORE DELETE ON knowledge_decisions
BEGIN
    SELECT RAISE(ABORT, 'knowledge_decisions is append-only');
END;

-- Each time a person turns knowledge on or off for the project, newest last. The newest row is the setting now; a project without a row has knowledge off, so its agents neither search nor record entries until a person chooses it.
CREATE TABLE knowledge_switches (
    id INTEGER PRIMARY KEY CHECK (id > 0),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    set_by TEXT NOT NULL CHECK (length(set_by) BETWEEN 1 AND 128),
    created_at INTEGER NOT NULL CHECK (created_at BETWEEN -62167219200000 AND 253402300799999)
) STRICT;

CREATE TRIGGER knowledge_switches_no_update BEFORE UPDATE ON knowledge_switches
BEGIN
    SELECT RAISE(ABORT, 'knowledge_switches is append-only');
END;

CREATE TRIGGER knowledge_switches_no_delete BEFORE DELETE ON knowledge_switches
BEGIN
    SELECT RAISE(ABORT, 'knowledge_switches is append-only');
END;
