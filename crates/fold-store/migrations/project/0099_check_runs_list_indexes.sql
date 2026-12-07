-- The list of check runs pages newest first by `number` and filters on one or more of these columns. Each index ends in `number`, so a filtered page is read in order and stops at its limit; the task and changeset filters already have their indexes.
CREATE INDEX check_runs_state_number ON check_runs (state, number);
CREATE INDEX check_runs_stage_number ON check_runs (stage, number);
CREATE INDEX check_runs_purpose_number ON check_runs (purpose, number);
CREATE INDEX check_runs_proposal_number ON check_runs (proposal_id, number) WHERE proposal_id IS NOT NULL;
CREATE INDEX check_runs_batch_number ON check_runs (review_batch_id, number) WHERE review_batch_id IS NOT NULL;
