-- A page of the ended proposals of one state walks that state's index in `closed_at`, number order, so the read never touches a row of the other state. Proposals that ended before `closed_at` existed have a NULL there and come last. A query for one state does not imply the predicate of `proposals_ended_closed_at`, so the planner never picks that index for it.
CREATE INDEX proposals_integrated_closed_at ON proposals (closed_at, number) WHERE state = 'integrated';
CREATE INDEX proposals_closed_closed_at ON proposals (closed_at, number) WHERE state = 'closed';
