-- How many model requests the worker's own model made in the turn, as the runtime's result counts them; subagent and advisor requests are counted apart. NULL when the runtime gave no count fold can trust for the turn: an interrupted, failed or synthetic turn, omp, and every turn recorded before this column.
ALTER TABLE worker_turns ADD COLUMN model_calls INTEGER CHECK (model_calls >= 1);
