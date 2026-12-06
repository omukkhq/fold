-- A queued start that its starter put first: it runs before every other waiting start, after the resumes fold owes.
ALTER TABLE worker_start_queue ADD COLUMN priority INTEGER NOT NULL DEFAULT 0 CONSTRAINT worker_start_queue_priority_values CHECK (priority IN (0, 1));

DROP TRIGGER worker_start_queue_ends_once;

-- A queued start ends once and keeps what it asked for.
CREATE TRIGGER worker_start_queue_ends_once BEFORE UPDATE ON worker_start_queue
WHEN OLD.ended_at IS NOT NULL
    OR NEW.id IS NOT OLD.id
    OR NEW.role IS NOT OLD.role
    OR NEW.area_id IS NOT OLD.area_id
    OR NEW.name IS NOT OLD.name
    OR NEW.review_plan_id IS NOT OLD.review_plan_id
    OR NEW.model IS NOT OLD.model
    OR NEW.instructions IS NOT OLD.instructions
    OR NEW.queued_by IS NOT OLD.queued_by
    OR NEW.queued_at IS NOT OLD.queued_at
    OR NEW.priority IS NOT OLD.priority
BEGIN
    SELECT RAISE(ABORT, 'a queued worker start only ends, once');
END;
