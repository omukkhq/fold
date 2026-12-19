-- A task that a lead split off a published task has no receipt of its own. Its turns are charged to the receipt of the nearest published task above it through parent links, resolved when the turn is recorded, so a link removed or a parent deleted later never moves them. Turns recorded before this migration keep only their own receipt.
ALTER TABLE worker_turns ADD COLUMN owner_via_task_number INTEGER REFERENCES plan_candidate_tasks (task_number)
    CONSTRAINT worker_turns_owner_via CHECK (
        owner_via_task_number IS NULL
        OR (owner_task_number IS NULL AND phase IN ('build', 'rework', 'review'))
    );

-- SQLite takes no recursive query in a trigger, so the writer alone holds that the task is above the turn's subject.
CREATE TRIGGER worker_turns_owner_via BEFORE INSERT ON worker_turns
WHEN NEW.owner_via_task_number IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'worker_turns owner via')
    WHERE NOT EXISTS (
        SELECT 1 FROM tasks s
        WHERE s.id = COALESCE(NEW.task_id, (SELECT task_id FROM proposals WHERE id = NEW.proposal_id))
            AND s.number <> NEW.owner_via_task_number
            AND NOT EXISTS (SELECT 1 FROM plan_candidate_tasks WHERE task_number = s.number)
    );
END;
