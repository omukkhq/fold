-- The main agent adopts tasks into a milestone and moves a task between milestones itself: personal main with the user's words for the exact change, and either main while the goal's granted delegation holds and the goal is not paused. A person still decides every other adoption and move. An adoption under a delegation needs no operation flag of the terms and neither uses nor counts toward their revision limit, because it creates no task and changes no published work. A move records who made it and the grounds of an agent's move: the user's words, or the digest of the delegation it ran under. SQLite cannot change a CHECK in place, so `milestone_task_moves` is made again with its rows under its own name; the foreign keys of `worker_turns` and the views that name it hold again once it exists, and the foreign key checks wait for the commit.
PRAGMA defer_foreign_keys = ON;

DROP TRIGGER plan_decisions_adoption_human;

DROP TRIGGER plan_decisions_delegated;

-- A delegated publication stays inside the exact terms a person granted for the active goal version, while they are neither withdrawn nor expired. Publish covers only the first plan of a milestone. An adoption needs only the standing grant: it creates no task, needs no operation flag, and neither uses nor counts toward the revision limit.
CREATE TRIGGER plan_decisions_delegated BEFORE INSERT ON plan_decisions
WHEN NEW.action = 'delegated' AND NOT EXISTS (
    SELECT 1 FROM plan_candidates c
    JOIN goal_delegations d ON d.goal_id = c.goal_id AND d.version = c.goal_version
    JOIN goal_delegation_grants g ON g.goal_id = d.goal_id AND g.version = d.version AND g.digest = d.digest
    WHERE c.name = NEW.name AND c.version = NEW.version
      AND NEW.delegation_digest = d.digest
      AND NOT EXISTS (SELECT 1 FROM goal_delegation_revocations r WHERE r.goal_id = d.goal_id AND r.version = d.version)
      AND (d.expires_at IS NULL OR d.expires_at > NEW.created_at)
      AND c.goal_version = (SELECT MAX(version) FROM goal_decisions WHERE goal_id = c.goal_id AND action = 'approve')
      AND json_array_length(c.command) <= d.max_tasks_per_revision
      AND (
          c.kind = 'adoption'
          OR (
              SELECT COUNT(*) FROM plan_decisions prior
              JOIN plan_candidates pc ON pc.name = prior.name AND pc.version = prior.version
              WHERE prior.action = 'delegated' AND pc.goal_id = c.goal_id AND pc.goal_version = c.goal_version
                AND pc.kind <> 'adoption'
          ) < d.max_revisions
      )
      AND NOT EXISTS (
          SELECT 1 FROM plan_operations o WHERE o.name = c.name AND o.version = c.version
            AND CASE o.op
                WHEN 'split' THEN d.op_split
                WHEN 'order' THEN d.op_order
                WHEN 'add_prerequisite' THEN d.op_add_prerequisite
                WHEN 'retry' THEN d.op_retry
                WHEN 'adopt' THEN 1
                ELSE 0 END = 0
      )
      AND (c.kind <> 'plan' OR (d.op_publish = 1 AND c.expected_plan_revision = 0))
)
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_delegated');
END;

CREATE TABLE milestone_task_moves_copy AS SELECT * FROM milestone_task_moves ORDER BY id;

DROP TABLE milestone_task_moves;

-- Each change of the milestone that owns a task after its first owner, in order. A task's first owner is the milestone receipt that created it or its row in `milestone_adoptions`; each later owner is a row here, so the newest row is the task's latest owner and no earlier record changes. An `adoption` row is an adoption of a task whose latest owner's goal was cancelled: it is inserted before its decision, like an adoption record, at the position of its operation. A `transfer` row is a move of an open task from the milestone that owns it to a milestone of an active goal version, with the reason; `plan_revision` is the target milestone's published revision when the task joined it. A person moves a task on their own authority; the main agent moves one with the user's words (`approval`) or under the target goal's granted delegation (`delegation_digest`). Like a receipt, the rows keep the public number after a task is deleted.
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
    actor TEXT CONSTRAINT milestone_task_moves_actor_present CHECK (trim(actor) <> '' AND actor <> 'fold'),
    reason TEXT CONSTRAINT milestone_task_moves_reason_present CHECK (
        trim(reason, char(9, 10, 11, 12, 13, 32)) <> '' AND instr(reason, char(0)) = 0 AND length(reason) <= 1000
    ),
    request_key TEXT CONSTRAINT milestone_task_moves_request_key_valid CHECK (
        length(request_key) BETWEEN 1 AND 128 AND request_key = trim(request_key) AND instr(request_key, char(0)) = 0
        AND request_key NOT GLOB ('*[' || char(1) || '-' || char(31, 127) || '-' || char(159) || ']*')
    ),
    created_at INTEGER,
    approval TEXT CONSTRAINT milestone_task_moves_approval_present CHECK (
        trim(approval, char(9, 10, 11, 12, 13, 32)) <> '' AND instr(approval, char(0)) = 0 AND length(approval) <= 2000
    ),
    delegation_digest TEXT CONSTRAINT milestone_task_moves_digest_hex CHECK (
        length(delegation_digest) = 64 AND delegation_digest NOT GLOB '*[^0-9a-f]*'
    ),
    CONSTRAINT milestone_task_moves_shape CHECK (
        CASE kind
            WHEN 'adoption' THEN name IS NOT NULL AND version IS NOT NULL AND position IS NOT NULL
                AND milestone_number IS NULL AND goal_version IS NULL AND from_milestone_number IS NULL
                AND plan_revision IS NULL AND actor IS NULL AND reason IS NULL AND request_key IS NULL AND created_at IS NULL
                AND approval IS NULL AND delegation_digest IS NULL
            ELSE name IS NULL AND version IS NULL AND position IS NULL
                AND milestone_number IS NOT NULL AND goal_version IS NOT NULL AND from_milestone_number IS NOT NULL
                AND plan_revision IS NOT NULL AND actor IS NOT NULL AND reason IS NOT NULL AND request_key IS NOT NULL
                AND created_at IS NOT NULL AND milestone_number <> from_milestone_number
        END
    ),
    -- A person's move carries no grounds; an agent's move carries exactly one.
    CONSTRAINT milestone_task_moves_grounds CHECK (
        kind <> 'transfer'
        OR (actor GLOB 'human:?*' AND trim(substr(actor, 7)) <> '' AND approval IS NULL AND delegation_digest IS NULL)
        OR (actor NOT GLOB 'human:*' AND (approval IS NULL) <> (delegation_digest IS NULL))
    ),
    UNIQUE (name, version, position),
    UNIQUE (actor, request_key),
    FOREIGN KEY (name, version) REFERENCES plan_decisions (name, version) DEFERRABLE INITIALLY DEFERRED
);

INSERT INTO milestone_task_moves (
    id, task_number, kind, name, version, position, milestone_number, goal_version, from_milestone_number,
    plan_revision, actor, reason, request_key, created_at
)
SELECT id, task_number, kind, name, version, position, milestone_number, goal_version, from_milestone_number,
       plan_revision, actor, reason, request_key, created_at
FROM milestone_task_moves_copy ORDER BY id;

DROP TABLE milestone_task_moves_copy;

CREATE INDEX milestone_task_moves_task ON milestone_task_moves (task_number, id);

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

-- A transfer moves an existing task from the milestone that owns it now to another milestone of the active, approved version of a goal that is not cancelled. An agent's move under a delegation names the digest of the target goal version's granted delegation, while it is neither withdrawn nor expired.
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

    SELECT RAISE(ABORT, 'milestone_task_moves_delegated')
    WHERE NEW.delegation_digest IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM milestones m
        JOIN goal_delegations d ON d.goal_id = m.goal_id AND d.version = NEW.goal_version
        JOIN goal_delegation_grants g ON g.goal_id = d.goal_id AND g.version = d.version AND g.digest = d.digest
        WHERE m.number = NEW.milestone_number
          AND d.digest = NEW.delegation_digest
          AND NOT EXISTS (SELECT 1 FROM goal_delegation_revocations r WHERE r.goal_id = d.goal_id AND r.version = d.version)
          AND (d.expires_at IS NULL OR d.expires_at > NEW.created_at)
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
