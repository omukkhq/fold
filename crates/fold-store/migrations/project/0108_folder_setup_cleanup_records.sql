-- Setup and cleanup of the folders fold makes. `folder_runs_due` holds a command that fold must run for a folder, written before the run starts and deleted when the run ends, so a restarted daemon finds the runs that a stop cut short. `tree_hash` is the content tree whose fold-checks.toml gave the command. `folder` is the folder's path as the daemon names it; `kind` is check, workspace or review. At most one run of each phase is due for a folder.
CREATE TABLE folder_runs_due (
    id INTEGER PRIMARY KEY,
    folder TEXT NOT NULL CONSTRAINT folder_runs_due_folder_named CHECK (folder <> ''),
    kind TEXT NOT NULL CONSTRAINT folder_runs_due_kind_values CHECK (kind IN ('check', 'workspace', 'review')),
    phase TEXT NOT NULL CONSTRAINT folder_runs_due_phase_values CHECK (phase IN ('setup', 'cleanup')),
    tree_hash TEXT NOT NULL,
    due_at INTEGER NOT NULL
);

CREATE UNIQUE INDEX folder_runs_due_one_per_phase ON folder_runs_due (folder, phase);

-- A cleanup that failed or timed out, kept so `fld gc` can run the same command again: `tree_hash` is the content tree whose fold-checks.toml gave the command. A row is open until its cleanup passes, which sets `ended_at`; a folder has one open row at most. `outcome` is failed or timed_out; `log` is the end of the command's log.
CREATE TABLE failed_cleanups (
    id INTEGER PRIMARY KEY,
    folder TEXT NOT NULL CONSTRAINT failed_cleanups_folder_named CHECK (folder <> ''),
    kind TEXT NOT NULL CONSTRAINT failed_cleanups_kind_values CHECK (kind IN ('check', 'workspace', 'review')),
    tree_hash TEXT NOT NULL,
    outcome TEXT NOT NULL CONSTRAINT failed_cleanups_outcome_values CHECK (outcome IN ('failed', 'timed_out')),
    exit_code INTEGER,
    log TEXT NOT NULL DEFAULT '',
    failed_at INTEGER NOT NULL,
    ended_at INTEGER,
    CONSTRAINT failed_cleanups_end_after_failure CHECK (ended_at IS NULL OR ended_at >= failed_at)
);

CREATE UNIQUE INDEX failed_cleanups_one_open_per_folder ON failed_cleanups (folder) WHERE ended_at IS NULL;

CREATE TRIGGER failed_cleanups_no_delete BEFORE DELETE ON failed_cleanups
BEGIN
    SELECT RAISE(ABORT, 'failed_cleanups rows are never deleted');
END;

-- A row changes once: an open row gets its `ended_at`.
CREATE TRIGGER failed_cleanups_end_once BEFORE UPDATE ON failed_cleanups
WHEN OLD.ended_at IS NOT NULL
  OR NEW.id <> OLD.id OR NEW.folder <> OLD.folder OR NEW.kind <> OLD.kind
  OR NEW.tree_hash <> OLD.tree_hash OR NEW.outcome <> OLD.outcome
  OR NEW.exit_code IS NOT OLD.exit_code OR NEW.log <> OLD.log OR NEW.failed_at <> OLD.failed_at
BEGIN
    SELECT RAISE(ABORT, 'failed_cleanups_end_once');
END;
