-- A restart can launch a replacement before the held turn reaches it. Keep the launch that actually hit the login or quota error until that turn finishes or waits again. An existing wait has no proven launch.
ALTER TABLE worker_processes ADD COLUMN wait_route_id INTEGER REFERENCES worker_session_routes (id)
    CONSTRAINT worker_processes_wait_route CHECK (
        wait_route_id IS NULL OR (wait_reason IS NOT NULL AND wait_reason IN ('login', 'usage_limit'))
    );

CREATE TRIGGER worker_processes_no_initial_wait_route BEFORE INSERT ON worker_processes
WHEN NEW.wait_route_id IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'worker_processes_wait_route');
END;

-- Check the binding when the wait is written, not when a restart changes the PID or session.
CREATE TRIGGER worker_processes_wait_launch BEFORE UPDATE OF wait_route_id, wait_account, wait_reason ON worker_processes
WHEN NEW.wait_route_id IS NOT NULL AND NOT EXISTS (
    SELECT 1 FROM worker_session_routes r
    WHERE r.id = NEW.wait_route_id AND r.worker_process_id = NEW.id
      AND r.session_id = NEW.session_id AND r.started_at = NEW.started_at AND r.pid IS NEW.pid
      AND (NEW.wait_account IS NULL OR r.account = NEW.wait_account)
)
BEGIN
    SELECT RAISE(ABORT, 'worker_processes_wait_route');
END;
