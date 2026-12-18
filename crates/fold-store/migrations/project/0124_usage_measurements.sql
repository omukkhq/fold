-- A launch that turned the advisor off differs from one that left the advisor to the runtime's own default, which a NULL advisor alone cannot tell. The effort a launch passed stays NULL until fold passes one; NULL is the runtime's default.
ALTER TABLE worker_session_routes ADD COLUMN advisor_disabled INTEGER NOT NULL DEFAULT 0
    CONSTRAINT worker_session_routes_advisor_disabled CHECK (
        advisor_disabled IN (0, 1) AND (advisor_disabled = 0 OR advisor IS NULL)
    );
ALTER TABLE worker_session_routes ADD COLUMN effort TEXT
    CONSTRAINT worker_session_routes_effort CHECK (
        effort IN ('minimal', 'low', 'medium', 'high', 'xhigh', 'max')
    );

-- Thinking tokens are part of the output tokens; NULL is a runtime that did not report them.
ALTER TABLE worker_turns ADD COLUMN thinking_tokens INTEGER
    CONSTRAINT worker_turns_thinking_count CHECK (thinking_tokens >= 0);

-- Why a task worker reworks: the review asked for changes, the checks failed, or both. It is read at the start of the turn, like the version, so a later verdict cannot change it.
ALTER TABLE worker_turns ADD COLUMN rework_cause TEXT
    CONSTRAINT worker_turns_rework_cause CHECK (
        rework_cause IS NULL OR (rework_cause IN ('changes', 'checks', 'both') AND phase = 'rework')
    );
ALTER TABLE worker_processes ADD COLUMN turn_rework_cause TEXT
    CONSTRAINT worker_processes_turn_rework_cause CHECK (
        turn_rework_cause IN ('changes', 'checks', 'both')
    );

DROP TRIGGER worker_turn_start;
CREATE TRIGGER worker_turn_start AFTER UPDATE OF state ON worker_processes
WHEN NEW.state = 'working' AND OLD.state IN ('starting', 'idle')
    AND NEW.role IN ('task_worker', 'reviewer')
BEGIN
    UPDATE worker_processes
    SET (turn_task_id, turn_version_id, turn_rework_cause) = (
        SELECT b.task_id, (
            SELECT v.id FROM proposal_versions v
            WHERE v.proposal_id = COALESCE(b.proposal_id, (
                SELECT p.id FROM proposals p
                JOIN workers k ON k.id = p.author_worker_id AND k.agent_id = b.agent_id
                WHERE p.task_id = b.task_id AND p.state = 'open'
                    AND (p.checks_failed OR (
                        SELECT verdict FROM proposal_verdicts WHERE proposal_id = p.id
                    ) = 'request_changes')
            ))
            ORDER BY v.version DESC LIMIT 1
        ), CASE WHEN b.proposal_id IS NULL THEN (
            SELECT CASE WHEN p.checks_failed AND f.verdict = 'request_changes' THEN 'both'
                        WHEN p.checks_failed THEN 'checks'
                        ELSE 'changes' END
            FROM proposals p
            JOIN workers k ON k.id = p.author_worker_id AND k.agent_id = b.agent_id
            LEFT JOIN proposal_verdicts f ON f.proposal_id = p.id
            WHERE p.task_id = b.task_id AND p.state = 'open'
                AND (p.checks_failed OR f.verdict = 'request_changes')
        ) END
        FROM worker_turn_subjects b WHERE b.id = NEW.id
    )
    WHERE id = NEW.id;
END;

DROP TRIGGER worker_turn_clear;
CREATE TRIGGER worker_turn_clear AFTER UPDATE OF state, session_id ON worker_processes
WHEN (NEW.state IN ('starting', 'idle') OR NEW.session_id <> OLD.session_id)
    AND (NEW.turn_task_id IS NOT NULL OR NEW.turn_version_id IS NOT NULL OR NEW.turn_rework_cause IS NOT NULL)
BEGIN
    UPDATE worker_processes
    SET turn_task_id = NULL, turn_version_id = NULL, turn_rework_cause = NULL
    WHERE id = NEW.id;
END;

-- Each model's own share of one turn, from the runtime's per-model counts since its previous result. Rows exist only when their dollars add up to the turn's cost; no rows means the split is unknown.
CREATE TABLE worker_turn_models (
    id INTEGER PRIMARY KEY,
    turn_id INTEGER NOT NULL REFERENCES worker_turns (id),
    model TEXT NOT NULL CHECK (length(CAST(model AS BLOB)) BETWEEN 1 AND 128),
    cost_micro_usd INTEGER NOT NULL CHECK (cost_micro_usd >= 0),
    input_tokens INTEGER NOT NULL CHECK (input_tokens >= 0),
    output_tokens INTEGER NOT NULL CHECK (output_tokens >= 0),
    cache_read_tokens INTEGER NOT NULL CHECK (cache_read_tokens >= 0),
    cache_write_tokens INTEGER NOT NULL CHECK (cache_write_tokens >= 0),
    thinking_tokens INTEGER CHECK (thinking_tokens >= 0),
    UNIQUE (turn_id, model)
) STRICT;

CREATE TRIGGER worker_turn_models_no_update BEFORE UPDATE ON worker_turn_models
BEGIN
    SELECT RAISE(ABORT, 'worker_turn_models is append-only');
END;

CREATE TRIGGER worker_turn_models_no_delete BEFORE DELETE ON worker_turn_models
BEGIN
    SELECT RAISE(ABORT, 'worker_turn_models is append-only');
END;

-- The advisor's and the subagents' calls in one turn, by model. A NULL model is one the runtime did not name. Tokens are all NULL for calls whose tokens cannot be attributed to the turn; rows with tokens add up to the turn's helper columns.
CREATE TABLE worker_turn_helper_models (
    id INTEGER PRIMARY KEY,
    turn_id INTEGER NOT NULL REFERENCES worker_turns (id),
    kind TEXT NOT NULL CHECK (kind IN ('advisor', 'subagent')),
    model TEXT CHECK (length(CAST(model AS BLOB)) BETWEEN 1 AND 128),
    calls INTEGER NOT NULL CHECK (calls >= 0),
    input_tokens INTEGER,
    output_tokens INTEGER,
    cache_read_tokens INTEGER,
    cache_write_tokens INTEGER,
    CONSTRAINT worker_turn_helper_models_tokens CHECK (
        (input_tokens IS NULL AND output_tokens IS NULL AND cache_read_tokens IS NULL AND cache_write_tokens IS NULL)
        OR min(input_tokens, output_tokens, cache_read_tokens, cache_write_tokens) >= 0 IS TRUE
    )
) STRICT;

CREATE UNIQUE INDEX worker_turn_helper_models_one ON worker_turn_helper_models (turn_id, kind, IFNULL(model, ''));

CREATE TRIGGER worker_turn_helper_models_no_update BEFORE UPDATE ON worker_turn_helper_models
BEGIN
    SELECT RAISE(ABORT, 'worker_turn_helper_models is append-only');
END;

CREATE TRIGGER worker_turn_helper_models_no_delete BEFORE DELETE ON worker_turn_helper_models
BEGIN
    SELECT RAISE(ABORT, 'worker_turn_helper_models is append-only');
END;
