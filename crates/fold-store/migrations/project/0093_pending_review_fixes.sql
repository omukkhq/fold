-- A reviewer's fix that waits for the author's turn to end: `submit_review_fix` stores it while the author's worker works, and fold makes it the next version of the proposal when that turn ends, or drops it when another version comes first. `version` is the version the fix starts from, `checkout_id` the reviewer's review checkout, `worker_id` the reviewer's worker, and `tree_hash` on `base_revision_id` the fixed files, whose objects are written before the row. `files` lists the fixed paths and `evidence` is the evidence of the version the fix makes. A proposal has at most one pending fix; the row is deleted when the fix is applied or dropped.
CREATE TABLE pending_review_fixes (
    id INTEGER PRIMARY KEY,
    proposal_id INTEGER NOT NULL UNIQUE REFERENCES proposals (id),
    version INTEGER NOT NULL,
    checkout_id INTEGER NOT NULL REFERENCES workspaces (id),
    worker_id INTEGER NOT NULL REFERENCES workers (id),
    base_revision_id INTEGER NOT NULL REFERENCES revisions (id),
    tree_hash TEXT NOT NULL,
    evidence TEXT NOT NULL CONSTRAINT pending_review_fixes_evidence_present CHECK (length(evidence) >= 1),
    intent TEXT
        CONSTRAINT pending_review_fixes_intent_shape CHECK (
            intent IS NULL OR (
                json_valid(intent)
                AND json_type(intent, '$.summary') IS 'text'
                AND json_type(intent, '$.parts') IS 'array'
            )
        ),
    files TEXT NOT NULL
        CONSTRAINT pending_review_fixes_files_shape CHECK (
            json_valid(files) AND json_type(files) IS 'array' AND json_array_length(files) >= 1
        ),
    checks_changed INTEGER NOT NULL CONSTRAINT pending_review_fixes_checks_changed_flag CHECK (checks_changed IN (0, 1)),
    created_at INTEGER NOT NULL,
    FOREIGN KEY (proposal_id, version) REFERENCES proposal_versions (proposal_id, version)
);

CREATE INDEX pending_review_fixes_checkout ON pending_review_fixes (checkout_id);
