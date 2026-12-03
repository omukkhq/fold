-- The setup preflight: fold runs the `[setup]` of main's fold-checks.toml in its check folder before task workers start, and a failed result that no human let pass refuses task worker starts. One row for each result. `checks_file` is the blob hash of main's fold-checks.toml at `revision_id`, NULL when main has no such file. `result` `no_setup` records that main's file has no `[setup]` after a stored failure, so that failure refuses no more starts; a project that never had a `[setup]` has no rows. Only a failed result takes an override, and only once.
CREATE TABLE setup_preflights (
    id INTEGER PRIMARY KEY,
    revision_id INTEGER NOT NULL REFERENCES revisions (id),
    checks_file TEXT,
    result TEXT NOT NULL CONSTRAINT setup_preflights_result_values CHECK (result IN ('passed', 'failed', 'no_setup')),
    exit_code INTEGER,
    log TEXT NOT NULL DEFAULT '',
    started_at INTEGER NOT NULL,
    finished_at INTEGER NOT NULL,
    overridden_by TEXT,
    overridden_at INTEGER,
    CONSTRAINT setup_preflights_override_whole CHECK ((overridden_by IS NULL) = (overridden_at IS NULL)),
    CONSTRAINT setup_preflights_override_of_failure CHECK (overridden_at IS NULL OR result = 'failed')
);

CREATE TRIGGER setup_preflights_no_delete BEFORE DELETE ON setup_preflights
BEGIN
    SELECT RAISE(ABORT, 'setup_preflights rows are never deleted');
END;
