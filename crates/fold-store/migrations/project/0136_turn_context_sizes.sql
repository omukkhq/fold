-- The context of a turn's caller requests: the input, cache read and cache write of its first request and of its largest. NULL when the runtime reported no caller request for the turn, as omp and every turn recorded before these columns.
ALTER TABLE worker_turns ADD COLUMN first_context_tokens INTEGER CHECK (first_context_tokens >= 0);
ALTER TABLE worker_turns ADD COLUMN peak_context_tokens INTEGER CHECK (
    (peak_context_tokens IS NULL AND first_context_tokens IS NULL)
    OR (peak_context_tokens >= first_context_tokens) IS TRUE
);

-- The turn's cache writes by the lifetime the runtime wrote them for. NULL when the runtime gave no split that adds up to the turn's cache writes.
ALTER TABLE worker_turns ADD COLUMN cache_write_5m_tokens INTEGER CHECK (cache_write_5m_tokens >= 0);
ALTER TABLE worker_turns ADD COLUMN cache_write_1h_tokens INTEGER CHECK (
    (cache_write_1h_tokens IS NULL AND cache_write_5m_tokens IS NULL)
    OR (cache_write_1h_tokens >= 0 AND cache_write_5m_tokens + cache_write_1h_tokens = cache_write_tokens) IS TRUE
);
