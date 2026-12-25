-- The model a planned task of a draft asks its task worker to use, which publication stores on the task; null follows the area, role and default model.
ALTER TABLE task_plan_draft_tasks ADD COLUMN model TEXT CONSTRAINT task_plan_draft_tasks_model_present CHECK (model <> '');
