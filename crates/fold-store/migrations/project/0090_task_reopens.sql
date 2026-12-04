-- `completions` is rebuilt with its own row id, so a human task that a reopen made open again can take a new completion. Nothing refers to it, so dropping the old table touches no other row; its append-only triggers and its kind trigger go with it and are made again. The rows are copied in the order they were written, so the row id orders the completions of a task.
CREATE TABLE completions_new (
    id INTEGER PRIMARY KEY,
    task_id INTEGER NOT NULL REFERENCES tasks (id),
    kind TEXT NOT NULL CONSTRAINT completions_kind_values CHECK (kind IN ('integration', 'children', 'check', 'human')),
    integration_id INTEGER REFERENCES integrations (id),
    created_at INTEGER NOT NULL,
    CONSTRAINT completions_integration_matches_kind CHECK (
        (kind = 'integration' AND integration_id IS NOT NULL)
        OR (kind IN ('children', 'check', 'human') AND integration_id IS NULL)
    )
);

INSERT INTO completions_new (task_id, kind, integration_id, created_at)
SELECT task_id, kind, integration_id, created_at FROM completions ORDER BY created_at, task_id;

DROP TABLE completions;

ALTER TABLE completions_new RENAME TO completions;

CREATE INDEX completions_task ON completions (task_id);

CREATE TRIGGER completions_no_update BEFORE UPDATE ON completions
BEGIN
    SELECT RAISE(ABORT, 'completions is append-only');
END;

CREATE TRIGGER completions_no_delete BEFORE DELETE ON completions
BEGIN
    SELECT RAISE(ABORT, 'completions is append-only');
END;

-- A human task is done only when a person marks it, and only a human task takes that completion.
CREATE TRIGGER completions_human_kind BEFORE INSERT ON completions
WHEN (NEW.kind = 'human') <> ((SELECT kind FROM tasks WHERE id = NEW.task_id) IS 'human')
BEGIN
    SELECT RAISE(ABORT, 'completions_human_kind');
END;

-- A reopen reverses one completion of a human task that a person marked Done by mistake: a human, or the main agent with the user's own words for it. It names the completion it reverses, so the order of completions and reopens has no tie of time.
CREATE TABLE task_reopens (
    id INTEGER PRIMARY KEY,
    task_id INTEGER NOT NULL REFERENCES tasks (id),
    completion_id INTEGER NOT NULL UNIQUE REFERENCES completions (id),
    reopened_by_agent_id INTEGER REFERENCES agents (id),
    reopened_by_human TEXT CONSTRAINT task_reopens_human_present CHECK (reopened_by_human <> ''),
    user_words TEXT CONSTRAINT task_reopens_user_words_present CHECK (trim(user_words) <> ''),
    created_at INTEGER NOT NULL,
    CONSTRAINT task_reopens_exactly_one_actor CHECK ((reopened_by_agent_id IS NULL) <> (reopened_by_human IS NULL)),
    CONSTRAINT task_reopens_agent_quotes_the_user CHECK (reopened_by_agent_id IS NULL OR user_words IS NOT NULL)
);

CREATE INDEX task_reopens_task ON task_reopens (task_id);

CREATE INDEX task_reopens_agent ON task_reopens (reopened_by_agent_id);

CREATE TRIGGER task_reopens_no_update BEFORE UPDATE ON task_reopens
BEGIN
    SELECT RAISE(ABORT, 'task_reopens is append-only');
END;

CREATE TRIGGER task_reopens_no_delete BEFORE DELETE ON task_reopens
BEGIN
    SELECT RAISE(ABORT, 'task_reopens is append-only');
END;

-- Only a human task reopens: the work of every other kind is integrated, checked or done by its children, and a new task carries a change of it.
CREATE TRIGGER task_reopens_human_kind BEFORE INSERT ON task_reopens
WHEN (SELECT kind FROM tasks WHERE id = NEW.task_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'task_reopens_human_kind');
END;

-- A reopen names the newest completion of its own task; the unique `completion_id` refuses a second reopen of it.
CREATE TRIGGER task_reopens_newest_completion BEFORE INSERT ON task_reopens
WHEN NEW.completion_id IS NOT (SELECT MAX(id) FROM completions WHERE task_id = NEW.task_id)
BEGIN
    SELECT RAISE(ABORT, 'task_reopens_newest_completion');
END;

-- A task takes a new completion only when a reopen reversed each earlier one, so completions and reopens of a task alternate and a Done task never completes twice.
CREATE TRIGGER completions_task_open BEFORE INSERT ON completions
WHEN (SELECT COUNT(*) FROM completions WHERE task_id = NEW.task_id)
    <> (SELECT COUNT(*) FROM task_reopens WHERE task_id = NEW.task_id)
BEGIN
    SELECT RAISE(ABORT, 'completions_task_open');
END;
