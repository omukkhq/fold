-- A run that ended as cancelled keeps who cancelled it and why on the run: `cancelled_by` is the public name of the actor, `cancel_cause` is `worker_stop` or `project_pause` when fold cancelled the run for that reason, and `cancel_stopped_worker` names the worker of a `worker_stop`. All three are null for a run that was not cancelled, and the last two for a plain cancel.
ALTER TABLE check_runs ADD COLUMN cancelled_by TEXT;
ALTER TABLE check_runs ADD COLUMN cancel_cause TEXT;
ALTER TABLE check_runs ADD COLUMN cancel_stopped_worker TEXT;

-- The end-once trigger refuses every update of an ended run, so it is dropped for the fill and created again, with the same body, right after.
DROP TRIGGER check_runs_end_once;

-- One-time fill from the newest `checks.finished` event of each run that ended as cancelled.
WITH latest AS (
    SELECT c.id AS run_id,
           json_extract(e.data, '$.by') AS by,
           json_extract(e.data, '$.cause') AS cause,
           json_extract(e.data, '$.stopped_worker') AS worker,
           ROW_NUMBER() OVER (PARTITION BY c.id ORDER BY e.seq DESC) AS newest
    FROM check_runs c
    JOIN events e ON e.task_id = c.task_id
                 AND e.type = 'checks.finished'
                 AND json_extract(e.data, '$.run') = 'cr-' || c.number
    WHERE c.reason = 'cancelled'
)
UPDATE check_runs
SET cancelled_by = latest.by,
    cancel_cause = CASE
        WHEN latest.cause = 'project_pause' THEN 'project_pause'
        WHEN latest.cause = 'worker_stop' AND latest.worker IS NOT NULL THEN 'worker_stop'
    END,
    cancel_stopped_worker = CASE
        WHEN latest.cause = 'worker_stop' THEN latest.worker
    END
FROM latest
WHERE latest.run_id = check_runs.id AND latest.newest = 1;

-- A run ends once: only its state, reason, end time and cancel columns change, and only from `running`.
CREATE TRIGGER check_runs_end_once BEFORE UPDATE ON check_runs
WHEN OLD.state <> 'running'
    OR NEW.id IS NOT OLD.id
    OR NEW.number IS NOT OLD.number
    OR NEW.stage IS NOT OLD.stage
    OR NEW.purpose IS NOT OLD.purpose
    OR NEW.task_id IS NOT OLD.task_id
    OR NEW.workspace_id IS NOT OLD.workspace_id
    OR NEW.worker_id IS NOT OLD.worker_id
    OR NEW.proposal_id IS NOT OLD.proposal_id
    OR NEW.version_id IS NOT OLD.version_id
    OR NEW.base_revision_id IS NOT OLD.base_revision_id
    OR NEW.tree_hash IS NOT OLD.tree_hash
    OR NEW.actor IS NOT OLD.actor
    OR NEW.title IS NOT OLD.title
    OR NEW.evidence IS NOT OLD.evidence
    OR NEW.created_at IS NOT OLD.created_at
    OR NEW.changeset_id IS NOT OLD.changeset_id
BEGIN
    SELECT RAISE(ABORT, 'check_runs_end_once');
END;
