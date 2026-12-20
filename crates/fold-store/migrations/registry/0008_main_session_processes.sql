-- The Claude Code process of each personal main session that connected to the daemon, with its start time as the process table gives it, which tells it from a later process with the same pid. A request from a process under it never acts as a human for a decision. The rows outlive a daemon restart, so the process stays known while it runs.
CREATE TABLE main_session_processes (
    pid INTEGER PRIMARY KEY CHECK (pid > 1),
    started TEXT NOT NULL CHECK (started <> ''),
    recorded_at INTEGER NOT NULL
);
