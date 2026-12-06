-- What a parked worker waits for besides its parker's go: each row names one task or one ask (a message that asks the humans). fold tells the parker once every wait of the park is met and then deletes the rows; every park replaces them, and a start of the row ends the park, so the rows of a row that is no longer parked are never read. A deleted task's wait goes away with the task.
CREATE TABLE worker_park_waits (
    id INTEGER PRIMARY KEY,
    worker_process_id INTEGER NOT NULL REFERENCES worker_processes (id),
    task_id INTEGER REFERENCES tasks (id) ON DELETE CASCADE,
    message_id INTEGER REFERENCES messages (id),
    CONSTRAINT worker_park_waits_one_target CHECK ((task_id IS NULL) <> (message_id IS NULL))
);

-- Not partial, so a lookup by worker_process_id alone uses them; SQLite counts NULLs as distinct, so each stays unique per worker and target.
CREATE UNIQUE INDEX worker_park_waits_task ON worker_park_waits (worker_process_id, task_id);

CREATE UNIQUE INDEX worker_park_waits_message ON worker_park_waits (worker_process_id, message_id);

-- 1 while the park names waits in `worker_park_waits`, so a park whose last wait went away with its deleted task is met, while a park that named none waits only for its parker's go. Only a parked row holds 1, so every write that ends a park ends its waits too.
ALTER TABLE worker_processes ADD COLUMN parked_on_waits INTEGER NOT NULL DEFAULT 0
    CONSTRAINT worker_processes_parked_on_waits_flag CHECK (parked_on_waits = 0 OR (parked_on_waits = 1 AND parked_at IS NOT NULL));

-- The rows whose waits fold checks after each task or ask change, so the check reads only them.
CREATE INDEX worker_processes_parked_on_waits ON worker_processes (id) WHERE parked_on_waits = 1;
