-- A writer reads the clock before it waits for the single writer, so `created_at` does not rise with `seq`. A read of the events after a moment selects them by time through this index, never by a `seq` bound derived from a time.
CREATE INDEX events_created_at ON events (created_at);
