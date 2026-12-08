DROP TRIGGER worker_start_queue_ends_once;

-- A queued start keeps its starter, place and work; while it waits a merge may raise its priority and replace its model or instructions; it ends once.
CREATE TRIGGER worker_start_queue_ends_once BEFORE UPDATE ON worker_start_queue
WHEN OLD.ended_at IS NOT NULL
    OR NEW.id IS NOT OLD.id
    OR NEW.role IS NOT OLD.role
    OR NEW.area_id IS NOT OLD.area_id
    OR NEW.name IS NOT OLD.name
    OR NEW.review_plan_id IS NOT OLD.review_plan_id
    OR NEW.queued_by IS NOT OLD.queued_by
    OR NEW.queued_at IS NOT OLD.queued_at
    OR NEW.priority < OLD.priority
BEGIN
    SELECT RAISE(ABORT, 'a queued worker start only ends, once');
END;
