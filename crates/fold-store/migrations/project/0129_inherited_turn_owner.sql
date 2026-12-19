-- A task that a lead split off a published task has no receipt of its own. Its turns are charged to the receipt of the nearest published task above it through parent links, resolved when the turn is recorded, so a link removed or a parent deleted later never moves them. Turns recorded before this migration keep only their own receipt.
ALTER TABLE worker_turns ADD COLUMN owner_via_task_number INTEGER REFERENCES plan_candidate_tasks (task_number)
    CONSTRAINT worker_turns_owner_via CHECK (
        owner_via_task_number IS NULL
        OR (owner_task_number IS NULL AND phase IS NOT NULL AND phase IN ('build', 'rework', 'review'))
    );

-- A build, rework or review turn without its own owner stores exactly the receipt of the nearest published task above its subject, fewest parent links first, then the lowest number, at most 64 links up; none when its subject has a receipt of its own or no such task exists.
CREATE TRIGGER worker_turns_owner_via BEFORE INSERT ON worker_turns
WHEN NEW.owner_task_number IS NULL AND NEW.phase IN ('build', 'rework', 'review')
BEGIN
    SELECT RAISE(ABORT, 'worker_turns owner via')
    WHERE NEW.owner_via_task_number IS NOT (
        WITH RECURSIVE above (task_id, depth) AS (
            SELECT COALESCE(NEW.task_id, (SELECT task_id FROM proposals WHERE id = NEW.proposal_id)), 0
            UNION
            SELECT c.task_id, h.depth + 1 FROM above h
            JOIN checklist_items i ON i.linked_task_id = h.task_id
            JOIN checklists c ON c.id = i.checklist_id
            WHERE h.depth < 64
        )
        SELECT n.number FROM above h JOIN tasks n ON n.id = h.task_id
        JOIN plan_candidate_tasks r ON r.task_number = n.number
        JOIN plan_decisions d ON d.name = r.name AND d.version = r.version
        WHERE h.depth > 0 AND NOT EXISTS (
            SELECT 1 FROM above s JOIN tasks st ON st.id = s.task_id
            JOIN plan_candidate_tasks sr ON sr.task_number = st.number
            WHERE s.depth = 0
        )
        ORDER BY h.depth, n.number
        LIMIT 1
    );
END;
