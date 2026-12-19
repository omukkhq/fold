-- A delegation also names the providers, payers, spending ceiling and external resources a delegated change may reach; a change that names any other goes to a person. These terms are part of the digest a person grants, so a version with them is written in digest encoding 2, and a version written before keeps encoding 1 and the digest its grant names. SQLite cannot change a CHECK in place, so `goal_delegations` is made again with its rows under its own name; the foreign keys of its child sets and the triggers of other tables that name it hold again once it exists, and its own triggers are made after its rows are copied back, because the sealed trigger refuses a row whose version already exists.
PRAGMA defer_foreign_keys = ON;

CREATE TABLE goal_delegations_copy AS SELECT * FROM goal_delegations ORDER BY rowid;

DROP TABLE goal_delegations;

CREATE TABLE goal_delegations (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    digest TEXT NOT NULL CONSTRAINT goal_delegations_digest_hex CHECK (length(digest) = 64 AND digest NOT GLOB '*[^0-9a-f]*'),
    encoding INTEGER NOT NULL CONSTRAINT goal_delegations_encoding_known CHECK (encoding IN (1, 2)),
    op_publish INTEGER NOT NULL CONSTRAINT goal_delegations_op_publish_flag CHECK (op_publish IN (0, 1)),
    op_split INTEGER NOT NULL CONSTRAINT goal_delegations_op_split_flag CHECK (op_split IN (0, 1)),
    op_order INTEGER NOT NULL CONSTRAINT goal_delegations_op_order_flag CHECK (op_order IN (0, 1)),
    op_add_prerequisite INTEGER NOT NULL CONSTRAINT goal_delegations_op_add_prerequisite_flag CHECK (op_add_prerequisite IN (0, 1)),
    op_retry INTEGER NOT NULL CONSTRAINT goal_delegations_op_retry_flag CHECK (op_retry IN (0, 1)),
    allow_main_approves INTEGER NOT NULL CONSTRAINT goal_delegations_main_approves_flag CHECK (allow_main_approves IN (0, 1)),
    max_tasks_per_revision INTEGER NOT NULL CONSTRAINT goal_delegations_task_limit CHECK (max_tasks_per_revision BETWEEN 1 AND 100),
    max_revisions INTEGER NOT NULL CONSTRAINT goal_delegations_revision_limit CHECK (max_revisions BETWEEN 1 AND 1000),
    max_retries INTEGER NOT NULL CONSTRAINT goal_delegations_retry_limit CHECK (max_retries BETWEEN 0 AND 20),
    expires_at INTEGER,
    -- In micro-dollars, the spending all delegated revisions of the version may declare together. Without it, a change that declares spending goes to a person.
    max_spend_micro_usd INTEGER CONSTRAINT goal_delegations_spend_range CHECK (max_spend_micro_usd BETWEEN 1 AND 1000000000000000),
    CONSTRAINT goal_delegations_some_operation CHECK (op_publish + op_split + op_order + op_add_prerequisite + op_retry >= 1),
    CONSTRAINT goal_delegations_spend_encoding CHECK (encoding = 2 OR max_spend_micro_usd IS NULL),
    PRIMARY KEY (goal_id, version),
    FOREIGN KEY (goal_id, version) REFERENCES goal_versions (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

INSERT INTO goal_delegations (
    goal_id, version, digest, encoding, op_publish, op_split, op_order, op_add_prerequisite, op_retry,
    allow_main_approves, max_tasks_per_revision, max_revisions, max_retries, expires_at
)
SELECT goal_id, version, digest, encoding, op_publish, op_split, op_order, op_add_prerequisite, op_retry,
       allow_main_approves, max_tasks_per_revision, max_revisions, max_retries, expires_at
FROM goal_delegations_copy ORDER BY rowid;

DROP TABLE goal_delegations_copy;

CREATE TRIGGER goal_delegations_sealed BEFORE INSERT ON goal_delegations
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'goal_delegations_sealed');
END;

CREATE TRIGGER goal_delegations_no_update BEFORE UPDATE ON goal_delegations
BEGIN
    SELECT RAISE(ABORT, 'goal_delegations is append-only');
END;

CREATE TRIGGER goal_delegations_no_delete BEFORE DELETE ON goal_delegations
BEGIN
    SELECT RAISE(ABORT, 'goal_delegations is append-only');
END;

-- Providers as omp names them.
CREATE TABLE goal_delegation_providers (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    provider TEXT NOT NULL CONSTRAINT goal_delegation_providers_name CHECK (
        length(provider) BETWEEN 1 AND 64 AND provider GLOB '[a-z0-9]*' AND provider NOT GLOB '*[^a-z0-9._-]*'
    ),
    PRIMARY KEY (goal_id, version, provider),
    FOREIGN KEY (goal_id, version) REFERENCES goal_delegations (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

-- Payers are fold accounts, by name.
CREATE TABLE goal_delegation_payers (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    payer TEXT NOT NULL CONSTRAINT goal_delegation_payers_name CHECK (
        length(payer) BETWEEN 1 AND 32 AND payer GLOB '[a-z0-9]*' AND payer NOT GLOB '*[^a-z0-9_-]*'
    ),
    PRIMARY KEY (goal_id, version, payer),
    FOREIGN KEY (goal_id, version) REFERENCES goal_delegations (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

CREATE TABLE goal_delegation_resources (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    resource TEXT NOT NULL CONSTRAINT goal_delegation_resources_name CHECK (
        trim(resource) <> '' AND length(CAST(resource AS BLOB)) <= 128 AND NOT resource GLOB ('*[' || char(1) || '-' || char(31, 127) || ']*')
        AND instr(resource, char(0)) = 0
    ),
    PRIMARY KEY (goal_id, version, resource),
    FOREIGN KEY (goal_id, version) REFERENCES goal_delegations (goal_id, version) DEFERRABLE INITIALLY DEFERRED
);

CREATE TRIGGER goal_delegation_providers_sealed BEFORE INSERT ON goal_delegation_providers
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
    OR (SELECT encoding FROM goal_delegations WHERE goal_id = NEW.goal_id AND version = NEW.version) IS NOT 2
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_providers_sealed');
END;

CREATE TRIGGER goal_delegation_payers_sealed BEFORE INSERT ON goal_delegation_payers
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
    OR (SELECT encoding FROM goal_delegations WHERE goal_id = NEW.goal_id AND version = NEW.version) IS NOT 2
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_payers_sealed');
END;

CREATE TRIGGER goal_delegation_resources_sealed BEFORE INSERT ON goal_delegation_resources
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE goal_id = NEW.goal_id AND version = NEW.version)
    OR (SELECT encoding FROM goal_delegations WHERE goal_id = NEW.goal_id AND version = NEW.version) IS NOT 2
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_resources_sealed');
END;

CREATE TRIGGER goal_delegation_providers_no_update BEFORE UPDATE ON goal_delegation_providers
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_providers is append-only');
END;

CREATE TRIGGER goal_delegation_providers_no_delete BEFORE DELETE ON goal_delegation_providers
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_providers is append-only');
END;

CREATE TRIGGER goal_delegation_payers_no_update BEFORE UPDATE ON goal_delegation_payers
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_payers is append-only');
END;

CREATE TRIGGER goal_delegation_payers_no_delete BEFORE DELETE ON goal_delegation_payers
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_payers is append-only');
END;

CREATE TRIGGER goal_delegation_resources_no_update BEFORE UPDATE ON goal_delegation_resources
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_resources is append-only');
END;

CREATE TRIGGER goal_delegation_resources_no_delete BEFORE DELETE ON goal_delegation_resources
BEGIN
    SELECT RAISE(ABORT, 'goal_delegation_resources is append-only');
END;

-- What a revision brings in beyond the project's own work: each provider (declared, or named by a new task's model in the omp form), payer and external resource, sealed with the candidate as its criteria are.
CREATE TABLE plan_candidate_exposure (
    name TEXT NOT NULL,
    version INTEGER NOT NULL,
    kind TEXT NOT NULL CONSTRAINT plan_candidate_exposure_kind_values CHECK (kind IN ('provider', 'payer', 'external_resource')),
    value TEXT NOT NULL CONSTRAINT plan_candidate_exposure_value_present CHECK (
        trim(value) <> '' AND length(CAST(value AS BLOB)) <= 128 AND instr(value, char(0)) = 0
    ),
    PRIMARY KEY (name, version, kind, value),
    FOREIGN KEY (name, version) REFERENCES plan_candidates (name, version) DEFERRABLE INITIALLY DEFERRED
);

-- The spending a revision declares, in micro-dollars.
CREATE TABLE plan_candidate_spend (
    name TEXT NOT NULL,
    version INTEGER NOT NULL,
    spend_micro_usd INTEGER NOT NULL CONSTRAINT plan_candidate_spend_range CHECK (spend_micro_usd BETWEEN 1 AND 1000000000000000),
    PRIMARY KEY (name, version),
    FOREIGN KEY (name, version) REFERENCES plan_candidates (name, version) DEFERRABLE INITIALLY DEFERRED
);

CREATE TRIGGER plan_candidate_exposure_sealed BEFORE INSERT ON plan_candidate_exposure
WHEN EXISTS (SELECT 1 FROM plan_candidates WHERE name = NEW.name AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_exposure_sealed');
END;

CREATE TRIGGER plan_candidate_spend_sealed BEFORE INSERT ON plan_candidate_spend
WHEN EXISTS (SELECT 1 FROM plan_candidates WHERE name = NEW.name AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_spend_sealed');
END;

CREATE TRIGGER plan_candidate_exposure_no_update BEFORE UPDATE ON plan_candidate_exposure
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_exposure is append-only');
END;

CREATE TRIGGER plan_candidate_exposure_no_delete BEFORE DELETE ON plan_candidate_exposure
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_exposure is append-only');
END;

CREATE TRIGGER plan_candidate_spend_no_update BEFORE UPDATE ON plan_candidate_spend
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_spend is append-only');
END;

CREATE TRIGGER plan_candidate_spend_no_delete BEFORE DELETE ON plan_candidate_spend
BEGIN
    SELECT RAISE(ABORT, 'plan_candidate_spend is append-only');
END;

-- A delegated publication never brings in a provider, payer or external resource the granted terms do not list, nor spending past their ceiling, counted over every delegated revision of the goal version.
CREATE TRIGGER plan_decisions_delegated_boundaries BEFORE INSERT ON plan_decisions
WHEN NEW.action = 'delegated' AND EXISTS (
    SELECT 1 FROM plan_candidates c
    JOIN goal_delegations d ON d.goal_id = c.goal_id AND d.version = c.goal_version
    WHERE c.name = NEW.name AND c.version = NEW.version AND (
        EXISTS (
            SELECT 1 FROM plan_candidate_exposure x
            WHERE x.name = c.name AND x.version = c.version AND NOT EXISTS (
                SELECT 1 FROM goal_delegation_providers p
                WHERE x.kind = 'provider' AND p.goal_id = d.goal_id AND p.version = d.version AND p.provider = x.value
                UNION ALL
                SELECT 1 FROM goal_delegation_payers p
                WHERE x.kind = 'payer' AND p.goal_id = d.goal_id AND p.version = d.version AND p.payer = x.value
                UNION ALL
                SELECT 1 FROM goal_delegation_resources r
                WHERE x.kind = 'external_resource' AND r.goal_id = d.goal_id AND r.version = d.version AND r.resource = x.value
            )
        )
        OR EXISTS (
            SELECT 1 FROM plan_candidate_spend s
            WHERE s.name = c.name AND s.version = c.version AND (
                d.max_spend_micro_usd IS NULL
                OR s.spend_micro_usd + (
                    SELECT COALESCE(SUM(ps.spend_micro_usd), 0) FROM plan_decisions pd
                    JOIN plan_candidates pc ON pc.name = pd.name AND pc.version = pd.version
                    JOIN plan_candidate_spend ps ON ps.name = pd.name AND ps.version = pd.version
                    WHERE pd.action = 'delegated' AND pc.goal_id = c.goal_id AND pc.goal_version = c.goal_version
                ) > d.max_spend_micro_usd
            )
        )
    )
)
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_delegated_boundaries');
END;

-- A verification job: a criterion of an approved goal version that needs proof, who establishes it and where. It opens when a milestone plan that serves the criterion is published or when the criterion's work is ready for proof. Its status is not stored: a reader derives it from the criterion's evidence, so it is satisfied only by an evidence record, and no actor sets it.
CREATE TABLE verification_obligations (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    criterion_key TEXT NOT NULL,
    -- main links a check run or a flow test; a person attests a human criterion.
    responsible TEXT NOT NULL CONSTRAINT verification_obligations_responsible_values CHECK (responsible IN ('main', 'human')),
    target TEXT NOT NULL,
    cause TEXT NOT NULL CONSTRAINT verification_obligations_cause_values CHECK (cause IN ('plan_published', 'proof_due')),
    -- The milestone whose published plan opened the obligation; null when the proof became due.
    milestone_number INTEGER REFERENCES milestones (number),
    created_at INTEGER NOT NULL,
    CONSTRAINT verification_obligations_cause_milestone CHECK ((cause = 'plan_published') = (milestone_number IS NOT NULL)),
    PRIMARY KEY (goal_id, version, criterion_key),
    FOREIGN KEY (goal_id, version, criterion_key) REFERENCES goal_criteria (goal_id, version, key)
);

CREATE TRIGGER verification_obligations_approved BEFORE INSERT ON verification_obligations
WHEN NOT EXISTS (
    SELECT 1 FROM goal_decisions WHERE goal_id = NEW.goal_id AND version = NEW.version AND action = 'approve'
)
BEGIN
    SELECT RAISE(ABORT, 'verification_obligations_approved');
END;

CREATE TRIGGER verification_obligations_no_update BEFORE UPDATE ON verification_obligations
BEGIN
    SELECT RAISE(ABORT, 'verification_obligations is append-only');
END;

CREATE TRIGGER verification_obligations_no_delete BEFORE DELETE ON verification_obligations
BEGIN
    SELECT RAISE(ABORT, 'verification_obligations is append-only');
END;

-- Each state of a goal version that needs the main agent, written in the transaction of the message that told main of it. A state is told once: a later settle or a daemon start that finds it here sends nothing, and one that finds it missing, as when no main agent existed at the change, sends it.
CREATE TABLE goal_wakes (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    subject TEXT NOT NULL CONSTRAINT goal_wakes_subject_present CHECK (trim(subject) <> '' AND length(subject) <= 256),
    message_number INTEGER NOT NULL REFERENCES messages (number),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (goal_id, version, subject),
    FOREIGN KEY (goal_id, version) REFERENCES goal_versions (goal_id, version)
);

CREATE TRIGGER goal_wakes_no_update BEFORE UPDATE ON goal_wakes
BEGIN
    SELECT RAISE(ABORT, 'goal_wakes is append-only');
END;

CREATE TRIGGER goal_wakes_no_delete BEFORE DELETE ON goal_wakes
BEGIN
    SELECT RAISE(ABORT, 'goal_wakes is append-only');
END;
