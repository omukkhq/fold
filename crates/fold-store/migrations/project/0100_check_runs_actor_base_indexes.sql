-- The list of check runs filters by the run's actor and by its base revision, and pages newest first by `number`. Each index ends in `number`, so a filtered page is read in order and stops at its limit.
CREATE INDEX check_runs_actor_number ON check_runs (actor, number);
CREATE INDEX check_runs_base_number ON check_runs (base_revision_id, number);
