-- A draft plan keeps each planned task's feature mark until publication; rows stored before this column read as plain tasks.
ALTER TABLE task_plan_draft_tasks ADD COLUMN feature INTEGER NOT NULL DEFAULT 0 CONSTRAINT task_plan_draft_tasks_feature_flag CHECK (feature IN (0, 1));
