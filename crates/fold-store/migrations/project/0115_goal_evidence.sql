-- An integration check proves its merged tree, not the proposal tree and not
-- today's head. A batch checks the final tree once; every participating task
-- must also have published its checked version in that same batch.
CREATE VIEW goal_check_sources AS
SELECT run.number AS check_number, p.task_id, tested.number AS revision_number
FROM check_runs run
JOIN proposal_versions last ON last.id = run.version_id AND last.proposal_id = run.proposal_id
JOIN proposals last_proposal ON last_proposal.id = last.proposal_id AND last_proposal.task_id = run.task_id
JOIN integrations published ON published.proposal_id = last.proposal_id AND published.version_id = last.id
    AND published.kind = 'proposal' AND published.result = 'succeeded' AND published.review_batch_id IS run.review_batch_id
JOIN revisions tested ON tested.id = published.revision_id AND tested.integration_id = published.id AND tested.tree_hash = run.tree_hash
JOIN integrations member ON member.id = published.id OR member.review_batch_id = run.review_batch_id
JOIN proposal_versions v ON v.id = member.version_id AND v.proposal_id = member.proposal_id
JOIN proposals p ON p.id = v.proposal_id
JOIN revisions included ON included.id = member.revision_id AND included.integration_id = member.id
WHERE run.stage = 'integration' AND run.purpose = 'integrate' AND run.state = 'passed'
  AND EXISTS (SELECT 1 FROM check_results WHERE run_id = run.id AND kind = 'check' AND outcome = 'passed')
  AND NOT EXISTS (SELECT 1 FROM check_results WHERE run_id = run.id AND required = 1 AND outcome NOT IN ('passed', 'skipped'))
  AND (
    (run.review_batch_id IS NULL AND tested.parent_id = run.base_revision_id)
    OR (
        EXISTS (SELECT 1 FROM review_batch_integrations WHERE batch_id = run.review_batch_id
                AND check_run_id = run.id AND outcome = 'together')
        AND EXISTS (SELECT 1 FROM check_run_members WHERE run_id = run.id AND version_id = member.version_id)
        AND EXISTS (SELECT 1 FROM check_run_members WHERE run_id = run.id AND version_id = last.id)
        AND published.id = (SELECT MAX(id) FROM integrations WHERE review_batch_id = run.review_batch_id)
        AND run.base_revision_id = (
            SELECT r.parent_id FROM integrations i JOIN revisions r ON r.id = i.revision_id
            WHERE i.review_batch_id = run.review_batch_id ORDER BY i.id LIMIT 1
        )
    )
  );

-- Include captures and runs still in flight when the regression arrives.
-- A delayed verdict must not move an old test across this boundary.
CREATE VIEW goal_regression_boundaries AS
SELECT goal_id, version, key, CASE proof
    WHEN 'flow' THEN (SELECT COALESCE(MAX(id), 0) FROM flow_test_captures)
    WHEN 'check' THEN (SELECT COALESCE(MAX(number), 0) FROM check_runs)
    ELSE 0
END AS source_cutoff
FROM goal_criteria;

-- A criterion's history is also the receipt of every link, correction and
-- invalidation. The ordinal is public only within this exact criterion version.
CREATE TABLE criterion_evidence (
    id INTEGER PRIMARY KEY,
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    criterion_key TEXT NOT NULL,
    number INTEGER NOT NULL CONSTRAINT criterion_evidence_number_range CHECK (number BETWEEN 1 AND 4294967295),
    actor TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    passed INTEGER NOT NULL CONSTRAINT criterion_evidence_verdict CHECK (passed IN (0, 1)),
    revision_number INTEGER NOT NULL REFERENCES revisions (number),
    check_number INTEGER REFERENCES check_runs (number),
    task_id INTEGER REFERENCES tasks (id),
    origin TEXT,
    regression INTEGER REFERENCES requests (number),
    source_cutoff INTEGER,
    invalidates INTEGER,
    note TEXT NOT NULL CONSTRAINT criterion_evidence_note CHECK (
        length(note) BETWEEN 1 AND 1000 AND instr(note, char(0)) = 0 AND note = trim(note, char(9, 10, 11, 12, 13, 32))
    ),
    scope TEXT NOT NULL CONSTRAINT criterion_evidence_scope_present CHECK (trim(scope) <> ''),
    request_key TEXT NOT NULL CONSTRAINT criterion_evidence_request_key_valid CHECK (
        length(request_key) BETWEEN 1 AND 128 AND request_key = trim(request_key) AND instr(request_key, char(0)) = 0
        AND request_key NOT GLOB ('*[' || char(1) || '-' || char(31, 127) || '-' || char(159) || ']*')
    ),
    UNIQUE (goal_id, version, criterion_key, number),
    UNIQUE (actor, request_key),
    FOREIGN KEY (goal_id, version, criterion_key) REFERENCES goal_criteria (goal_id, version, key),
    FOREIGN KEY (goal_id, version, criterion_key, invalidates) REFERENCES criterion_evidence (goal_id, version, criterion_key, number),
    FOREIGN KEY (origin, task_id) REFERENCES flow_tests (origin, task_id),
    CONSTRAINT criterion_evidence_cutoff CHECK ((regression IS NULL) = (source_cutoff IS NULL)),
    CONSTRAINT criterion_evidence_source CHECK (
        (check_number IS NOT NULL) + (origin IS NOT NULL) + (regression IS NOT NULL) + (invalidates IS NOT NULL) <= 1
        AND (task_id IS NOT NULL) = (check_number IS NOT NULL OR origin IS NOT NULL)
        AND (invalidates IS NULL OR invalidates = number - 1)
        AND (passed = 0 OR (regression IS NULL AND invalidates IS NULL))
    )
);

CREATE INDEX criterion_evidence_history ON criterion_evidence (goal_id, version, id);
CREATE INDEX criterion_evidence_regressions ON criterion_evidence (goal_id, version, criterion_key, number)
    WHERE regression IS NOT NULL;

CREATE TRIGGER criterion_evidence_successor BEFORE INSERT ON criterion_evidence
WHEN NEW.number <> (
    SELECT COALESCE(MAX(number), 0) + 1 FROM criterion_evidence
    WHERE goal_id = NEW.goal_id AND version = NEW.version AND criterion_key = NEW.criterion_key
)
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence_successor');
END;

CREATE TRIGGER criterion_evidence_active BEFORE INSERT ON criterion_evidence
WHEN NEW.version IS NOT (SELECT MAX(version) FROM goal_decisions WHERE goal_id = NEW.goal_id AND action = 'approve')
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence_active');
END;

-- The authenticated actor is supplied by the service. Store a historical label,
-- not a live join that would erase a link on transfer of the main tag.
CREATE TRIGGER criterion_evidence_authority BEFORE INSERT ON criterion_evidence
WHEN NOT (NEW.actor GLOB 'human:?*' AND trim(substr(NEW.actor, 7)) <> '') AND (
    NOT EXISTS (SELECT 1 FROM agents a JOIN agent_tags t ON t.agent_id = a.id WHERE a.name = NEW.actor AND t.tag = 'main')
    OR (NEW.regression IS NULL AND EXISTS (
        SELECT 1 FROM goal_criteria WHERE goal_id = NEW.goal_id AND version = NEW.version AND key = NEW.criterion_key AND proof = 'human'
    ))
)
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence_authority');
END;

CREATE TRIGGER criterion_evidence_kind BEFORE INSERT ON criterion_evidence
WHEN NEW.regression IS NULL AND NEW.invalidates IS NULL AND NOT EXISTS (
    SELECT 1 FROM goal_criteria WHERE goal_id = NEW.goal_id AND version = NEW.version AND key = NEW.criterion_key
      AND proof = CASE WHEN NEW.check_number IS NOT NULL THEN 'check' WHEN NEW.origin IS NOT NULL THEN 'flow' ELSE 'human' END
)
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence_kind');
END;

CREATE TRIGGER criterion_evidence_owned BEFORE INSERT ON criterion_evidence
WHEN NEW.task_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM tasks t JOIN plan_candidate_tasks m ON m.task_number = t.number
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

CREATE TRIGGER criterion_evidence_check BEFORE INSERT ON criterion_evidence
WHEN NEW.check_number IS NOT NULL AND (NEW.passed <> 1 OR NOT EXISTS (
    SELECT 1 FROM goal_check_sources WHERE check_number = NEW.check_number AND task_id = NEW.task_id AND revision_number = NEW.revision_number
))
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence_check');
END;

CREATE TRIGGER criterion_evidence_flow BEFORE INSERT ON criterion_evidence
WHEN NEW.origin IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM flow_tests f JOIN flow_test_origins o ON o.origin = f.origin
    JOIN flow_test_captures c ON c.id = o.capture_id JOIN revisions r ON r.id = c.revision_id
    WHERE f.origin = NEW.origin AND f.task_id = NEW.task_id AND f.passed = NEW.passed AND r.number = NEW.revision_number
)
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence_flow');
END;

CREATE TRIGGER criterion_evidence_current_head BEFORE INSERT ON criterion_evidence
WHEN (NEW.invalidates IS NOT NULL OR NEW.regression IS NOT NULL) AND NEW.revision_number IS NOT (
    SELECT r.number FROM refs f JOIN revisions r ON r.id = f.revision_id WHERE f.name = 'main'
)
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence_current_head');
END;

CREATE TRIGGER criterion_evidence_regression BEFORE INSERT ON criterion_evidence
WHEN NEW.regression IS NOT NULL AND (
    NEW.source_cutoff IS NOT (SELECT source_cutoff FROM goal_regression_boundaries
        WHERE goal_id = NEW.goal_id AND version = NEW.version AND key = NEW.criterion_key)
    OR NOT EXISTS (
        SELECT 1 FROM criterion_evidence WHERE goal_id = NEW.goal_id AND version = NEW.version
          AND criterion_key = NEW.criterion_key AND number = NEW.number - 1 AND regression IS NULL
          AND (passed = 1 OR EXISTS (
              SELECT 1 FROM goal_outcome_proof WHERE goal_id = NEW.goal_id AND version = NEW.version AND criterion_key = NEW.criterion_key
          ))
    )
)
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence_regression');
END;

-- Draft, review and evidence commands share the actor's goal request keys.
CREATE TRIGGER criterion_evidence_unused_key BEFORE INSERT ON criterion_evidence
WHEN EXISTS (SELECT 1 FROM goal_versions WHERE created_by = NEW.actor AND request_key = NEW.request_key)
    OR EXISTS (SELECT 1 FROM goal_review_receipts WHERE actor = NEW.actor AND request_key = NEW.request_key)
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence_unused_key');
END;

CREATE TRIGGER goal_versions_not_evidence BEFORE INSERT ON goal_versions
WHEN EXISTS (SELECT 1 FROM criterion_evidence WHERE actor = NEW.created_by AND request_key = NEW.request_key)
BEGIN
    SELECT RAISE(ABORT, 'goal_versions_not_evidence');
END;

CREATE TRIGGER goal_review_receipts_not_evidence BEFORE INSERT ON goal_review_receipts
WHEN EXISTS (SELECT 1 FROM criterion_evidence WHERE actor = NEW.actor AND request_key = NEW.request_key)
BEGIN
    SELECT RAISE(ABORT, 'goal_review_receipts_not_evidence');
END;

CREATE TABLE goal_verification_notices (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    criterion_key TEXT NOT NULL,
    scope TEXT NOT NULL CONSTRAINT goal_verification_notices_scope_present CHECK (trim(scope) <> ''),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (goal_id, version, criterion_key, scope),
    FOREIGN KEY (goal_id, version, criterion_key) REFERENCES goal_criteria (goal_id, version, key)
);

CREATE TRIGGER goal_verification_notices_no_update BEFORE UPDATE ON goal_verification_notices
BEGIN
    SELECT RAISE(ABORT, 'goal_verification_notices is append-only');
END;

CREATE TRIGGER goal_verification_notices_no_delete BEFORE DELETE ON goal_verification_notices
BEGIN
    SELECT RAISE(ABORT, 'goal_verification_notices is append-only');
END;

CREATE TABLE milestone_verifications (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    milestone_key TEXT NOT NULL,
    scope TEXT NOT NULL CONSTRAINT milestone_verifications_scope_present CHECK (trim(scope) <> ''),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (goal_id, version, milestone_key, scope),
    FOREIGN KEY (goal_id, version, milestone_key) REFERENCES milestone_versions (goal_id, version, key)
);

CREATE TABLE goal_outcomes (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    revision_number INTEGER NOT NULL REFERENCES revisions (number),
    created_at INTEGER NOT NULL,
    PRIMARY KEY (goal_id, version),
    FOREIGN KEY (goal_id, version) REFERENCES goal_decisions (goal_id, version)
);

-- Insert the proof set first and seal it with the outcome. A later invalidation
-- appends evidence but can never alter the facts cited by this outcome.
CREATE TABLE goal_outcome_proof (
    goal_id INTEGER NOT NULL,
    version INTEGER NOT NULL,
    criterion_key TEXT NOT NULL,
    evidence_number INTEGER NOT NULL,
    PRIMARY KEY (goal_id, version, criterion_key),
    FOREIGN KEY (goal_id, version) REFERENCES goal_outcomes (goal_id, version) DEFERRABLE INITIALLY DEFERRED,
    FOREIGN KEY (goal_id, version, criterion_key, evidence_number) REFERENCES criterion_evidence (goal_id, version, criterion_key, number)
);

CREATE TRIGGER goal_outcome_proof_sealed BEFORE INSERT ON goal_outcome_proof
WHEN EXISTS (SELECT 1 FROM goal_outcomes WHERE goal_id = NEW.goal_id AND version = NEW.version)
BEGIN
    SELECT RAISE(ABORT, 'goal_outcome_proof_sealed');
END;

CREATE TRIGGER goal_outcomes_proven BEFORE INSERT ON goal_outcomes
WHEN NEW.version IS NOT (SELECT MAX(version) FROM goal_decisions WHERE goal_id = NEW.goal_id AND action = 'approve')
    OR EXISTS (
        SELECT 1 FROM goal_criteria c LEFT JOIN goal_outcome_proof p
          ON p.goal_id = c.goal_id AND p.version = c.version AND p.criterion_key = c.key
        WHERE c.goal_id = NEW.goal_id AND c.version = NEW.version AND c.required = 1 AND p.evidence_number IS NULL
    )
    OR EXISTS (
        SELECT 1 FROM goal_outcome_proof p JOIN criterion_evidence e
          ON e.goal_id = p.goal_id AND e.version = p.version AND e.criterion_key = p.criterion_key AND e.number = p.evidence_number
        WHERE p.goal_id = NEW.goal_id AND p.version = NEW.version AND (
            e.passed = 0 OR e.number <> (SELECT MAX(number) FROM criterion_evidence
                WHERE goal_id = e.goal_id AND version = e.version AND criterion_key = e.criterion_key)
        )
    )
BEGIN
    SELECT RAISE(ABORT, 'goal_outcomes_proven');
END;

CREATE TRIGGER plan_decisions_unachieved BEFORE INSERT ON plan_decisions
WHEN NEW.milestone_number IS NOT NULL AND EXISTS (
    SELECT 1 FROM plan_candidates c JOIN goal_outcomes o ON o.goal_id = c.goal_id AND o.version = c.goal_version
    WHERE c.name = NEW.name AND c.version = NEW.version
)
BEGIN
    SELECT RAISE(ABORT, 'plan_decisions_unachieved');
END;

CREATE TRIGGER criterion_evidence_no_update BEFORE UPDATE ON criterion_evidence
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence is append-only');
END;

CREATE TRIGGER criterion_evidence_no_delete BEFORE DELETE ON criterion_evidence
BEGIN
    SELECT RAISE(ABORT, 'criterion_evidence is append-only');
END;

CREATE TRIGGER milestone_verifications_no_update BEFORE UPDATE ON milestone_verifications
BEGIN
    SELECT RAISE(ABORT, 'milestone_verifications is append-only');
END;

CREATE TRIGGER milestone_verifications_no_delete BEFORE DELETE ON milestone_verifications
BEGIN
    SELECT RAISE(ABORT, 'milestone_verifications is append-only');
END;

CREATE TRIGGER goal_outcomes_no_update BEFORE UPDATE ON goal_outcomes
BEGIN
    SELECT RAISE(ABORT, 'goal_outcomes is append-only');
END;

CREATE TRIGGER goal_outcomes_no_delete BEFORE DELETE ON goal_outcomes
BEGIN
    SELECT RAISE(ABORT, 'goal_outcomes is append-only');
END;

CREATE TRIGGER goal_outcome_proof_no_update BEFORE UPDATE ON goal_outcome_proof
BEGIN
    SELECT RAISE(ABORT, 'goal_outcome_proof is append-only');
END;

CREATE TRIGGER goal_outcome_proof_no_delete BEFORE DELETE ON goal_outcome_proof
BEGIN
    SELECT RAISE(ABORT, 'goal_outcome_proof is append-only');
END;
