-- The model that a start_worker call asked for; null follows the task, area, role and default model. `worker_processes.model` is the model the row shows, never a request.
ALTER TABLE worker_processes ADD COLUMN requested_model TEXT;

-- The model a task asks its worker to use; null follows the area, role and default model.
ALTER TABLE tasks ADD COLUMN model TEXT;

-- The advisor model of an area's workers; null follows the role and default advisor.
ALTER TABLE areas ADD COLUMN advisor TEXT;
