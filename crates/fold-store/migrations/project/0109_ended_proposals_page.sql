-- A page of ended proposals walks this index in `closed_at`, number order, so the read never sorts or scans the open ones. Proposals that ended before `closed_at` existed have a NULL there and come last.
CREATE INDEX proposals_ended_closed_at ON proposals (closed_at, number) WHERE state IN ('integrated', 'closed');
