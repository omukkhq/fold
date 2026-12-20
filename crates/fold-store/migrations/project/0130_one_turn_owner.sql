-- One owner for each turn, fixed when the turn is recorded, in this order: the adoption of its subject task; else the subject's milestone receipt; else, for a build, rework or review turn, the adoption or milestone receipt of the nearest task above the subject through parent links that has one, fewest links first, then the lowest number, at most 64 links up, the adoption first when that task has both. A stand-alone receipt owns nothing and does not stop the walk. An adoption, link or deletion that comes later never moves a turn already recorded, and the cost read resolves each stored column by its own table, never by the task number alone.
ALTER TABLE worker_turns ADD COLUMN owner_via_adoption_task_number INTEGER REFERENCES milestone_adoptions (task_number)
    CONSTRAINT worker_turns_owner_via_adoption CHECK (
        owner_via_adoption_task_number IS NULL
        OR (owner_task_number IS NULL AND owner_adoption_task_number IS NULL AND owner_via_task_number IS NULL
            AND phase IS NOT NULL AND phase IN ('build', 'rework', 'review'))
    );

DROP TRIGGER worker_turns_owner_via;
DROP TRIGGER worker_turns_adoption_owner;

-- A turn with a phase stores exactly the owner above, and nothing in the other owner columns. A turn without one, the shape of turns recorded before phases, never names an adoption.
CREATE TRIGGER worker_turns_owner BEFORE INSERT ON worker_turns
BEGIN
    SELECT RAISE(ABORT, 'worker_turns owner')
    WHERE (NEW.phase IS NULL OR NEW.phase = 'unknown')
        AND (NEW.owner_adoption_task_number IS NOT NULL OR NEW.owner_via_adoption_task_number IS NOT NULL);

    SELECT RAISE(ABORT, 'worker_turns owner')
    WHERE NEW.phase IS NOT NULL AND NEW.phase <> 'unknown' AND NOT EXISTS (
        WITH RECURSIVE above (task_id, depth) AS (
            SELECT COALESCE(NEW.task_id, (SELECT task_id FROM proposals WHERE id = NEW.proposal_id)), 0
            UNION
            SELECT c.task_id, h.depth + 1 FROM above h
            JOIN checklist_items i ON i.linked_task_id = h.task_id
            JOIN checklists c ON c.id = i.checklist_id
            WHERE h.depth < 64
        ),
        nearest (depth, number, adopted) AS (
            SELECT h.depth, n.number, EXISTS (SELECT 1 FROM milestone_adoptions a WHERE a.task_number = n.number)
            FROM above h JOIN tasks n ON n.id = h.task_id
            WHERE EXISTS (SELECT 1 FROM milestone_task_owners o WHERE o.task_number = n.number)
              AND (h.depth = 0 OR NEW.phase IN ('build', 'rework', 'review'))
            ORDER BY h.depth, n.number
            LIMIT 1
        )
        SELECT 1 FROM (SELECT 1) one LEFT JOIN nearest e ON 1
        WHERE NEW.owner_adoption_task_number IS (CASE WHEN e.depth = 0 AND e.adopted THEN e.number END)
          AND NEW.owner_task_number IS (CASE WHEN e.depth = 0 AND NOT e.adopted THEN e.number END)
          AND NEW.owner_via_adoption_task_number IS (CASE WHEN e.depth > 0 AND e.adopted THEN e.number END)
          AND NEW.owner_via_task_number IS (CASE WHEN e.depth > 0 AND NOT e.adopted THEN e.number END)
    );
END;
