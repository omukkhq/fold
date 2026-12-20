-- A claim can be released and another acquired in a single turn. A batch therefore has no single owner, even if one of its claims was renewed last.
CREATE VIEW worker_turn_subjects AS
SELECT w.id, w.role, w.agent_id,
       CASE WHEN w.role = 'task_worker' THEN (
           SELECT CASE WHEN count(*) = 1 THEN min(task_id) END
           FROM worker_tasks WHERE worker_process_id = w.id
       ) END AS task_id,
       CASE WHEN w.role = 'reviewer' THEN (
           SELECT CASE WHEN count(*) = 1 THEN min(proposal_id) END
           FROM worker_proposals WHERE worker_process_id = w.id
       ) END AS proposal_id
FROM worker_processes w;

-- The author may publish the correction and the reviewer may decide the revision before a result arrives. Capture the revision on entry to working, not on a later stream frame or by looking up the current verdict at read time.
ALTER TABLE worker_processes ADD COLUMN turn_task_id INTEGER REFERENCES tasks (id) ON DELETE SET NULL;
ALTER TABLE worker_processes ADD COLUMN turn_version_id INTEGER REFERENCES proposal_versions (id);

CREATE TRIGGER worker_turn_start AFTER UPDATE OF state ON worker_processes
WHEN NEW.state = 'working' AND OLD.state IN ('starting', 'idle')
    AND NEW.role IN ('task_worker', 'reviewer')
BEGIN
    UPDATE worker_processes
    SET (turn_task_id, turn_version_id) = (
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
        )
        FROM worker_turn_subjects b WHERE b.id = NEW.id
    )
    WHERE id = NEW.id;
END;

CREATE TRIGGER worker_turn_clear AFTER UPDATE OF state, session_id ON worker_processes
WHEN (NEW.state IN ('starting', 'idle') OR NEW.session_id <> OLD.session_id)
    AND (NEW.turn_task_id IS NOT NULL OR NEW.turn_version_id IS NOT NULL)
BEGIN
    UPDATE worker_processes SET turn_task_id = NULL, turn_version_id = NULL WHERE id = NEW.id;
END;

-- Both foreign keys point into immutable history. One published task receipt names exactly one plan, including the approved goal version and milestone. Never infer a launch or an owner for turns written before this migration.
ALTER TABLE worker_turns ADD COLUMN launch_id INTEGER REFERENCES worker_session_routes (id);
ALTER TABLE worker_turns ADD COLUMN owner_task_number INTEGER REFERENCES plan_candidate_tasks (task_number);
ALTER TABLE worker_turns ADD COLUMN version_id INTEGER REFERENCES proposal_versions (id);
ALTER TABLE worker_turns ADD COLUMN phase TEXT CHECK (
    phase IN ('build', 'rework', 'review', 'shared', 'unknown')
    AND (phase <> 'rework' OR (task_id IS NOT NULL AND version_id IS NOT NULL))
    AND (phase <> 'build' OR task_id IS NOT NULL)
    AND (phase <> 'review' OR proposal_id IS NOT NULL)
    AND (phase <> 'shared' OR (task_id IS NULL AND proposal_id IS NULL))
);

-- NULL report flags are historical. The old ledger cannot distinguish a missing report from zero. Helper counts are subsets, never extra charges.
ALTER TABLE worker_turns ADD COLUMN cost_reported INTEGER CHECK (cost_reported IN (0, 1));
ALTER TABLE worker_turns ADD COLUMN tokens_reported INTEGER CHECK (tokens_reported IN (0, 1));
ALTER TABLE worker_turns ADD COLUMN advisor_input INTEGER;
ALTER TABLE worker_turns ADD COLUMN advisor_output INTEGER;
ALTER TABLE worker_turns ADD COLUMN advisor_read INTEGER;
ALTER TABLE worker_turns ADD COLUMN advisor_write INTEGER;
ALTER TABLE worker_turns ADD COLUMN advisor_calls INTEGER CHECK (
    (advisor_calls IS NULL AND advisor_input IS NULL AND advisor_output IS NULL AND advisor_read IS NULL AND advisor_write IS NULL)
    OR min(advisor_calls, advisor_input, advisor_output, advisor_read, advisor_write) >= 0 IS TRUE
);
ALTER TABLE worker_turns ADD COLUMN subagent_input INTEGER;
ALTER TABLE worker_turns ADD COLUMN subagent_output INTEGER;
ALTER TABLE worker_turns ADD COLUMN subagent_read INTEGER;
ALTER TABLE worker_turns ADD COLUMN subagent_write INTEGER;
ALTER TABLE worker_turns ADD COLUMN subagent_calls INTEGER CHECK (
    (subagent_calls IS NULL AND subagent_input IS NULL AND subagent_output IS NULL AND subagent_read IS NULL AND subagent_write IS NULL)
    OR min(subagent_calls, subagent_input, subagent_output, subagent_read, subagent_write) >= 0 IS TRUE
);

CREATE TRIGGER worker_turns_measurements BEFORE INSERT ON worker_turns
BEGIN
    SELECT RAISE(ABORT, 'worker_turns is append-only')
    WHERE EXISTS (SELECT 1 FROM worker_turns WHERE id = NEW.id);

    SELECT RAISE(ABORT, 'worker_turns launch')
    WHERE NEW.launch_id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM worker_session_routes r JOIN worker_processes w ON w.id = r.worker_process_id
        WHERE r.id = NEW.launch_id AND w.id = NEW.worker_process_id
            AND r.session_id = w.session_id AND r.started_at = w.started_at AND r.pid IS w.pid
    );

    SELECT RAISE(ABORT, 'worker_turns owner')
    WHERE NEW.owner_task_number IS NOT NULL AND NEW.owner_task_number IS NOT (
        SELECT number FROM tasks WHERE id = COALESCE(NEW.task_id, (
            SELECT task_id FROM proposals WHERE id = NEW.proposal_id
        ))
    );

    SELECT RAISE(ABORT, 'worker_turns version')
    WHERE NEW.version_id IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM proposal_versions v JOIN proposals p ON p.id = v.proposal_id
        WHERE v.id = NEW.version_id AND (p.id = NEW.proposal_id OR p.task_id = NEW.task_id)
    );
END;
