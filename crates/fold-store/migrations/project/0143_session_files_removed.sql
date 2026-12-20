-- The session whose files garbage collection removed from fold's accounts folder after the worker last used it. A start that would resume that session begins a new one instead; a change of session leaves the value behind, so it names a session the row no longer resumes.
ALTER TABLE worker_processes ADD COLUMN removed_session TEXT
    CONSTRAINT worker_processes_removed_session CHECK (removed_session <> '');
