-- A `tool` question is answered by a named human, or denied by fold once the project's `permission_wait_minutes` passed without a person's answer. fold never allows a call.
DROP TRIGGER worker_permission_answers_tool_by_human;

CREATE TRIGGER worker_permission_answers_tool_by_human BEFORE INSERT ON worker_permission_answers
WHEN NEW.answered_by NOT LIKE 'human:_%'
    AND NOT (NEW.answered_by = 'fold' AND NEW.behavior = 'deny')
    AND (SELECT kind FROM worker_permission_questions WHERE id = NEW.question_id) <> 'ask'
BEGIN
    SELECT RAISE(ABORT, 'worker_permission_answers_tool_by_human');
END;
