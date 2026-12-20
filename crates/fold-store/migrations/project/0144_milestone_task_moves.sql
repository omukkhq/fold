-- Each change of the milestone that owns a task after its first owner, in order. A task's first owner is the milestone receipt that created it or its row in `milestone_adoptions`; each later owner is a row here, so the newest row is the task's latest owner and no earlier record changes. An `adoption` row is a person's adoption of a task whose latest owner's goal was cancelled: it is inserted before its decision, like an adoption record, at the position of its operation. A `transfer` row is a person's move of an open task from the milestone that owns it to a milestone of an active goal version, with the reason; `plan_revision` is the target milestone's published revision when the task joined it. Like a receipt, the rows keep the public number after a task is deleted.
CREATE TABLE milestone_task_moves (
    id INTEGER PRIMARY KEY,
    task_number INTEGER NOT NULL CONSTRAINT milestone_task_moves_number_range CHECK (task_number BETWEEN 1 AND 4294967295),
    kind TEXT NOT NULL CONSTRAINT milestone_task_moves_kind_values CHECK (kind IN ('adoption', 'transfer')),
    name TEXT,
    version INTEGER,
    position INTEGER CONSTRAINT milestone_task_moves_position_positive CHECK (position >= 1),
    milestone_number INTEGER REFERENCES milestones (number),
    goal_version INTEGER CONSTRAINT milestone_task_moves_goal_version_range CHECK (goal_version BETWEEN 1 AND 4294967295),
    from_milestone_number INTEGER REFERENCES milestones (number),
    plan_revision INTEGER CONSTRAINT milestone_task_moves_plan_revision_range CHECK (plan_revision BETWEEN 0 AND 4294967295),
    actor TEXT CONSTRAINT milestone_task_moves_human CHECK (actor GLOB 'human:?*' AND trim(substr(actor, 7)) <> ''),
    reason TEXT CONSTRAINT milestone_task_moves_reason_present CHECK (
        trim(reason, char(9, 10, 11, 12, 13, 32)) <> '' AND instr(reason, char(0)) = 0 AND length(reason) <= 1000
    ),
    request_key TEXT CONSTRAINT milestone_task_moves_request_key_valid CHECK (
        length(request_key) BETWEEN 1 AND 128 AND request_key = trim(request_key) AND instr(request_key, char(0)) = 0
        AND request_key NOT GLOB ('*[' || char(1) || '-' || char(31, 127) || '-' || char(159) || ']*')
    ),
    created_at INTEGER,
    CONSTRAINT milestone_task_moves_shape CHECK (
        CASE kind
            WHEN 'adoption' THEN name IS NOT NULL AND version IS NOT NULL AND position IS NOT NULL
                AND milestone_number IS NULL AND goal_version IS NULL AND from_milestone_number IS NULL
                AND plan_revision IS NULL AND actor IS NULL AND reason IS NULL AND request_key IS NULL AND created_at IS NULL
            ELSE name IS NULL AND version IS NULL AND position IS NULL
                AND milestone_number IS NOT NULL AND goal_version IS NOT NULL AND from_milestone_number IS NOT NULL
                AND plan_revision IS NOT NULL AND actor IS NOT NULL AND reason IS NOT NULL AND request_key IS NOT NULL
                AND created_at IS NOT NULL AND milestone_number <> from_milestone_number
        END
    ),
    UNIQUE (name, version, position),
    UNIQUE (actor, request_key),
    FOREIGN KEY (name, version) REFERENCES plan_decisions (name, version) DEFERRABLE INITIALLY DEFERRED
);

CREATE INDEX milestone_task_moves_task ON milestone_task_moves (task_number, id);

-- Every ownership record of every task: `seq` orders a task's records, 0 for its first owner and the row id for each later one. `source` names the table of the record, which a turn's owner column follows: `receipt`, `adoption` or `move`. Each column has one affinity in every arm, so SQLite pushes a lookup by `task_number` into each arm's index instead of reading every record.
CREATE VIEW milestone_task_records AS
SELECT p.task_number, CAST(0 AS INTEGER) AS seq, 'receipt' AS source, CAST(NULL AS INTEGER) AS move_id, p.name, p.version,
       d.milestone_number, CAST(d.expected_plan_revision + 1 AS INTEGER) AS plan_revision, c.goal_id, c.goal_version
FROM plan_candidate_tasks p JOIN plan_decisions d ON d.name = p.name AND d.version = p.version
JOIN plan_candidates c ON c.name = p.name AND c.version = p.version
WHERE d.milestone_number IS NOT NULL
UNION ALL
SELECT a.task_number, CAST(0 AS INTEGER), 'adoption', CAST(NULL AS INTEGER), a.name, a.version, d.milestone_number,
       CAST(d.expected_plan_revision + 1 AS INTEGER), c.goal_id, c.goal_version
FROM milestone_adoptions a JOIN plan_decisions d ON d.name = a.name AND d.version = a.version
JOIN plan_candidates c ON c.name = a.name AND c.version = a.version
WHERE d.milestone_number IS NOT NULL
UNION ALL
SELECT v.task_number, v.id, 'move', v.id, v.name, v.version, d.milestone_number,
       CAST(d.expected_plan_revision + 1 AS INTEGER), c.goal_id, c.goal_version
FROM milestone_task_moves v JOIN plan_decisions d ON d.name = v.name AND d.version = v.version
JOIN plan_candidates c ON c.name = v.name AND c.version = v.version
WHERE v.kind = 'adoption' AND d.milestone_number IS NOT NULL
UNION ALL
SELECT v.task_number, v.id, 'move', v.id, CAST(NULL AS TEXT), CAST(NULL AS INTEGER), v.milestone_number, v.plan_revision,
       m.goal_id, v.goal_version
FROM milestone_task_moves v JOIN milestones m ON m.number = v.milestone_number
WHERE v.kind = 'transfer';

-- The newest ownership record of each task, whatever its goal's control: the history a cancelled goal keeps of the tasks it last owned.
CREATE VIEW milestone_task_latest AS
SELECT r.task_number, r.seq, r.source, r.move_id, r.name, r.version, r.milestone_number, r.plan_revision, r.goal_id, r.goal_version
FROM milestone_task_records r
WHERE NOT EXISTS (
    SELECT 1 FROM milestone_task_moves v
    WHERE v.task_number = r.task_number AND v.id > r.seq
      AND (v.kind = 'transfer' OR EXISTS (
          SELECT 1 FROM plan_decisions d WHERE d.name = v.name AND d.version = v.version AND d.milestone_number IS NOT NULL
      ))
);

DROP VIEW milestone_task_owners;

-- The one current owner of each task: its newest ownership record, unless that record's goal is cancelled, which released the task to a normal task. An older record never owns the task again.
CREATE VIEW milestone_task_owners AS
SELECT l.task_number, l.seq, l.source, l.move_id, l.name, l.version, l.milestone_number, l.plan_revision, l.goal_id, l.goal_version
FROM milestone_task_latest l
WHERE COALESCE((SELECT c.action FROM goal_controls c WHERE c.goal_id = l.goal_id ORDER BY c.id DESC LIMIT 1), 'resume') <> 'cancel';

-- An adoption out of a cancelled goal: sealed like an adoption record, of an adoption, of a task whose latest owner's goal released it.
CREATE TRIGGER milestone_task_moves_adoption BEFORE INSERT ON milestone_task_moves
WHEN NEW.kind = 'adoption'
BEGIN
    SELECT RAISE(ABORT, 'milestone_adoptions_sealed')
    WHERE EXISTS (SELECT 1 FROM plan_decisions WHERE name = NEW.name AND version = NEW.version);

    SELECT RAISE(ABORT, 'milestone_adoptions_kind')
    WHERE NOT EXISTS (SELECT 1 FROM plan_candidates WHERE name = NEW.name AND version = NEW.version AND kind = 'adoption');

    SELECT RAISE(ABORT, 'milestone_adoptions_existing')
    WHERE NOT EXISTS (SELECT 1 FROM tasks WHERE number = NEW.task_number);

    SELECT RAISE(ABORT, 'milestone_task_moves_owner')
    WHERE NOT EXISTS (SELECT 1 FROM milestone_task_latest WHERE task_number = NEW.task_number)
        OR EXISTS (SELECT 1 FROM milestone_task_owners WHERE task_number = NEW.task_number);
END;

-- A transfer moves an existing task from the milestone that owns it now to another milestone of the active, approved version of a goal that is not cancelled.
CREATE TRIGGER milestone_task_moves_transfer BEFORE INSERT ON milestone_task_moves
WHEN NEW.kind = 'transfer'
BEGIN
    SELECT RAISE(ABORT, 'milestone_adoptions_existing')
    WHERE NOT EXISTS (SELECT 1 FROM tasks WHERE number = NEW.task_number);

    SELECT RAISE(ABORT, 'milestone_task_moves_owner')
    WHERE NEW.from_milestone_number IS NOT (
        SELECT milestone_number FROM milestone_task_owners WHERE task_number = NEW.task_number
    );

    SELECT RAISE(ABORT, 'milestone_task_moves_target')
    WHERE NOT EXISTS (
        SELECT 1 FROM milestones m
        JOIN milestone_versions v ON v.goal_id = m.goal_id AND v.key = m.key AND v.version = NEW.goal_version
        WHERE m.number = NEW.milestone_number
          AND NEW.goal_version = (SELECT MAX(version) FROM goal_decisions WHERE goal_id = m.goal_id AND action = 'approve')
          AND COALESCE((SELECT c.action FROM goal_controls c WHERE c.goal_id = m.goal_id ORDER BY c.id DESC LIMIT 1), 'resume') <> 'cancel'
    );
END;

CREATE TRIGGER milestone_task_moves_no_update BEFORE UPDATE ON milestone_task_moves
BEGIN
    SELECT RAISE(ABORT, 'milestone_task_moves is append-only');
END;

CREATE TRIGGER milestone_task_moves_no_delete BEFORE DELETE ON milestone_task_moves
BEGIN
    SELECT RAISE(ABORT, 'milestone_task_moves is append-only');
END;

-- A publication maps each task of its command, by key and in order, on its receipt; an adoption maps each adopted task at the position of its operation, as an adoption record for a task's first owner and as an adoption move for a task a cancelled goal released.
DROP TRIGGER plan_decisions_mapping;

CREATE TRIGGER plan_decisions_mapping BEFORE INSERT ON plan_decisions
WHEN (SELECT COUNT(*) FROM plan_candidate_tasks WHERE name = NEW.name AND version = NEW.version)
        <> CASE WHEN NEW.action = 'request_changes' THEN 0
                ELSE (SELECT CASE c.kind WHEN 'adoption' THEN 0 ELSE json_array_length(c.command) END
                      FROM plan_candidates c WHERE c.name = NEW.name AND c.version = NEW.version) END
    OR (SELECT COUNT(*) FROM milestone_adoptions WHERE name = NEW.name AND version = NEW.version)
        + (SELECT COUNT(*) FROM milestone_task_moves WHERE name = NEW.name AND version = NEW.version)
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
        LEFT JOIN milestone_task_moves v ON v.name = o.name AND v.version = o.version AND v.position = o.position
        WHERE o.name = NEW.name AND o.version = NEW.version AND o.op = 'adopt'
          AND COALESCE(a.task_number, v.task_number) IS NOT o.task_number
    ))
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_mapping');
END;

-- Evidence names a task whose current owner is a milestone of the goal version, by any ownership record.
DROP TRIGGER criterion_evidence_owned;

CREATE TRIGGER criterion_evidence_owned BEFORE INSERT ON criterion_evidence
WHEN NEW.task_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM tasks t JOIN milestone_task_owners m ON m.task_number = t.number
    JOIN milestones s ON s.number = m.milestone_number
    WHERE t.id = NEW.task_id AND m.goal_id = NEW.goal_id AND m.goal_version = NEW.version
      AND (
          NOT EXISTS (SELECT 1 FROM milestone_criteria WHERE goal_id = NEW.goal_id AND version = NEW.version AND criterion_key = NEW.criterion_key)
          OR EXISTS (SELECT 1 FROM milestone_criteria WHERE goal_id = NEW.goal_id AND version = NEW.version
                     AND criterion_key = NEW.criterion_key AND milestone_key = s.key)
      )
)
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence_owned');
END;

-- A turn on a task whose current owner is a move names that move; `owner_via_move_id` is the move of the nearest task above it, as for the other owner columns.
ALTER TABLE worker_turns ADD COLUMN owner_move_id INTEGER REFERENCES milestone_task_moves (id)
    CONSTRAINT worker_turns_owner_move CHECK (
        owner_move_id IS NULL
        OR (owner_task_number IS NULL AND owner_adoption_task_number IS NULL
            AND owner_via_task_number IS NULL AND owner_via_adoption_task_number IS NULL)
    );

ALTER TABLE worker_turns ADD COLUMN owner_via_move_id INTEGER REFERENCES milestone_task_moves (id)
    CONSTRAINT worker_turns_owner_via_move CHECK (
        owner_via_move_id IS NULL
        OR (owner_move_id IS NULL AND owner_task_number IS NULL AND owner_adoption_task_number IS NULL
            AND owner_via_task_number IS NULL AND owner_via_adoption_task_number IS NULL
            AND phase IS NOT NULL AND phase IN ('build', 'rework', 'review'))
    );

DROP TRIGGER worker_turns_owner;

-- One owner for each turn, fixed when the turn is recorded: the current owner of its subject task; else, for a build, rework or review turn, the current owner of the nearest task above the subject through parent links that has one, fewest links first, then the lowest number, at most 64 links up. The column follows the table of that owner's record. A task whose latest owner's goal is cancelled has no current owner, so its later turns are charged to the task above it or to nobody. A move, link or deletion that comes later never moves a turn already recorded.
CREATE TRIGGER worker_turns_owner BEFORE INSERT ON worker_turns
BEGIN
    SELECT RAISE(ABORT, 'worker_turns owner')
    WHERE (NEW.phase IS NULL OR NEW.phase = 'unknown')
        AND (NEW.owner_adoption_task_number IS NOT NULL OR NEW.owner_via_adoption_task_number IS NOT NULL
             OR NEW.owner_move_id IS NOT NULL OR NEW.owner_via_move_id IS NOT NULL);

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
        nearest (depth, number, source, move_id) AS (
            SELECT h.depth, n.number, o.source, o.move_id
            FROM above h JOIN tasks n ON n.id = h.task_id
            JOIN milestone_task_owners o ON o.task_number = n.number
            WHERE h.depth = 0 OR NEW.phase IN ('build', 'rework', 'review')
            ORDER BY h.depth, n.number
            LIMIT 1
        )
        SELECT 1 FROM (SELECT 1) one LEFT JOIN nearest e ON 1
        WHERE NEW.owner_task_number IS (CASE WHEN e.depth = 0 AND e.source = 'receipt' THEN e.number END)
          AND NEW.owner_adoption_task_number IS (CASE WHEN e.depth = 0 AND e.source = 'adoption' THEN e.number END)
          AND NEW.owner_move_id IS (CASE WHEN e.depth = 0 AND e.source = 'move' THEN e.move_id END)
          AND NEW.owner_via_task_number IS (CASE WHEN e.depth > 0 AND e.source = 'receipt' THEN e.number END)
          AND NEW.owner_via_adoption_task_number IS (CASE WHEN e.depth > 0 AND e.source = 'adoption' THEN e.number END)
          AND NEW.owner_via_move_id IS (CASE WHEN e.depth > 0 AND e.source = 'move' THEN e.move_id END)
    );
END;
