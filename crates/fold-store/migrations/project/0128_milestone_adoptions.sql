-- An adoption gives existing tasks a milestone without touching their receipts. A task on the receipt of a stand-alone plan keeps that receipt as history, and its adoption is a record of its own, so `plan_candidate_tasks` stays the record of which plan created a task. A task joins at most one milestone: its number is unique here, and a task on a milestone receipt is never adopted. Adoptions decided before this migration stay on `plan_candidate_tasks`, where their milestone decision makes them owned. Like a receipt, the rows keep the public number after a task is deleted, and are inserted before their decision.
CREATE TABLE milestone_adoptions (
    name TEXT NOT NULL,
    version INTEGER NOT NULL,
    position INTEGER NOT NULL CONSTRAINT milestone_adoptions_position_positive CHECK (position >= 1),
    task_number INTEGER NOT NULL UNIQUE CONSTRAINT milestone_adoptions_number_range CHECK (task_number BETWEEN 1 AND 4294967295),
    PRIMARY KEY (name, version, position),
    FOREIGN KEY (name, version) REFERENCES plan_decisions (name, version) DEFERRABLE INITIALLY DEFERRED
);

CREATE TRIGGER milestone_adoptions_sealed BEFORE INSERT ON milestone_adoptions
WHEN EXISTS (SELECT 1 FROM plan_decisions WHERE name = NEW.name AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'milestone_adoptions_sealed');
END;

CREATE TRIGGER milestone_adoptions_existing BEFORE INSERT ON milestone_adoptions
WHEN NOT EXISTS (SELECT 1 FROM tasks WHERE number = NEW.task_number)
BEGIN
    SELECT RAISE(ABORT, 'milestone_adoptions_existing');
END;

CREATE TRIGGER milestone_adoptions_kind BEFORE INSERT ON milestone_adoptions
WHEN NOT EXISTS (SELECT 1 FROM plan_candidates WHERE name = NEW.name AND version = NEW.version AND kind = 'adoption')
BEGIN
    SELECT RAISE(ABORT, 'milestone_adoptions_kind');
END;

CREATE TRIGGER milestone_adoptions_one_owner BEFORE INSERT ON milestone_adoptions
WHEN EXISTS (
    SELECT 1 FROM plan_candidate_tasks p JOIN plan_candidates c ON c.name = p.name AND c.version = p.version
    WHERE p.task_number = NEW.task_number AND c.goal_id IS NOT NULL
)
BEGIN
    SELECT RAISE(ABORT, 'milestone_adoptions_one_owner');
END;

CREATE TRIGGER plan_candidate_tasks_one_owner BEFORE INSERT ON plan_candidate_tasks
WHEN EXISTS (SELECT 1 FROM milestone_adoptions WHERE task_number = NEW.task_number)
    AND EXISTS (SELECT 1 FROM plan_candidates WHERE name = NEW.name AND version = NEW.version AND goal_id IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_tasks_one_owner');
END;

CREATE TRIGGER milestone_adoptions_no_update BEFORE UPDATE ON milestone_adoptions
BEGIN
    SELECT RAISE(ABORT, 'milestone_adoptions is append-only');
END;

CREATE TRIGGER milestone_adoptions_no_delete BEFORE DELETE ON milestone_adoptions
BEGIN
    SELECT RAISE(ABORT, 'milestone_adoptions is append-only');
END;

-- The one answer to which milestone owns a task: a milestone receipt, or an adoption. `plan_revision` is the milestone revision the task joined at.
CREATE VIEW milestone_task_owners AS
SELECT p.task_number, p.name, p.version, d.milestone_number, d.expected_plan_revision + 1 AS plan_revision
FROM plan_candidate_tasks p JOIN plan_decisions d ON d.name = p.name AND d.version = p.version
WHERE d.milestone_number IS NOT NULL
UNION ALL
SELECT a.task_number, a.name, a.version, d.milestone_number, d.expected_plan_revision + 1 AS plan_revision
FROM milestone_adoptions a JOIN plan_decisions d ON d.name = a.name AND d.version = a.version
WHERE d.milestone_number IS NOT NULL;

-- A publication maps each task of its command, by key and in order, on its receipt; an adoption maps each adopted task at the position of its operation, as an adoption record.
DROP TRIGGER plan_decisions_mapping;

CREATE TRIGGER plan_decisions_mapping BEFORE INSERT ON plan_decisions
WHEN (SELECT COUNT(*) FROM plan_candidate_tasks WHERE name = NEW.name AND version = NEW.version)
        <> CASE WHEN NEW.action = 'request_changes' THEN 0
                ELSE (SELECT CASE c.kind WHEN 'adoption' THEN 0 ELSE json_array_length(c.command) END
                      FROM plan_candidates c WHERE c.name = NEW.name AND c.version = NEW.version) END
    OR (SELECT COUNT(*) FROM milestone_adoptions WHERE name = NEW.name AND version = NEW.version)
        <> CASE WHEN NEW.action = 'request_changes' THEN 0
                ELSE (SELECT COUNT(*) FROM plan_operations WHERE name = NEW.name AND version = NEW.version AND op = 'adopt') END
    OR (NEW.action <> 'request_changes' AND EXISTS (
        SELECT 1 FROM plan_candidates c CROSS JOIN json_each(c.command) item
        LEFT JOIN plan_candidate_tasks t ON t.name = c.name AND t.version = c.version AND t.position = item.key + 1
        WHERE c.name = NEW.name AND c.version = NEW.version
          AND (t.key IS NULL OR t.key IS NOT json_extract(item.value, '$.key'))
    ))
    OR (NEW.action <> 'request_changes' AND EXISTS (
        SELECT 1 FROM plan_operations o
        LEFT JOIN milestone_adoptions a ON a.name = o.name AND a.version = o.version AND a.position = o.position
        WHERE o.name = NEW.name AND o.version = NEW.version AND o.op = 'adopt' AND a.task_number IS NOT o.task_number
    ))
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_mapping');
END;

-- Evidence names a task that a milestone of the goal version owns, by its receipt or its adoption.
DROP TRIGGER criterion_evidence_owned;

CREATE TRIGGER criterion_evidence_owned BEFORE INSERT ON criterion_evidence
WHEN NEW.task_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM tasks t JOIN milestone_task_owners m ON m.task_number = t.number
    JOIN plan_candidates c ON c.name = m.name AND c.version = m.version
    WHERE t.id = NEW.task_id AND c.goal_id = NEW.goal_id AND c.goal_version = NEW.version
      AND (
          NOT EXISTS (SELECT 1 FROM milestone_criteria WHERE goal_id = NEW.goal_id AND version = NEW.version AND criterion_key = NEW.criterion_key)
          OR EXISTS (SELECT 1 FROM milestone_criteria WHERE goal_id = NEW.goal_id AND version = NEW.version
                     AND criterion_key = NEW.criterion_key AND milestone_key = c.milestone_key)
      )
)
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence_owned');
END;

-- A turn names the adoption that owned its task when it was recorded; a turn from before the adoption names none, so history is never reassigned. A task on a stand-alone receipt keeps naming that receipt in `owner_task_number`, and the adoption wins over it.
ALTER TABLE worker_turns ADD COLUMN owner_adoption_task_number INTEGER REFERENCES milestone_adoptions (task_number);

CREATE TRIGGER worker_turns_adoption_owner BEFORE INSERT ON worker_turns
WHEN NEW.owner_adoption_task_number IS NOT NULL AND NEW.owner_adoption_task_number IS NOT (
    SELECT number FROM tasks WHERE id = COALESCE(NEW.task_id, (SELECT task_id FROM proposals WHERE id = NEW.proposal_id))
)
BEGIN
    SELECT RAISE(ABORT, 'worker_turns owner');
END;
