-- Why the newest failed turn stopped, when no timed retry passes the cause: a spend limit or cost cap, or a context too long for the model. It lives with last_error and ends with it. A stop is never a wait, so the wait columns and their CHECKs stay as they are.
ALTER TABLE worker_processes ADD COLUMN stop_reason TEXT
    CONSTRAINT worker_processes_stop_reason CHECK (
        stop_reason IS NULL OR (stop_reason IN ('cost_cap', 'context_exhausted') AND last_error IS NOT NULL)
    );
