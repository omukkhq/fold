-- The newest stopped worker processes come from this index in order, so a read of the last few never sorts or scans the whole history.
CREATE INDEX worker_processes_state_stopped_at ON worker_processes (state, stopped_at);
