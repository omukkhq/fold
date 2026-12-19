-- Each change of the project's team mode by a person, newest last. The newest row is the mode now; a project without a row uses the standard team, in which only an area lead starts a task worker. In the compact team the main agent also starts the task worker of a task whose area has no lead.
CREATE TABLE team_modes (
    id INTEGER PRIMARY KEY CHECK (id > 0),
    mode TEXT NOT NULL CHECK (mode IN ('standard', 'compact')),
    set_by TEXT NOT NULL CHECK (length(set_by) BETWEEN 1 AND 128),
    created_at INTEGER NOT NULL CHECK (created_at BETWEEN -62167219200000 AND 253402300799999)
) STRICT;

CREATE TRIGGER team_modes_no_update BEFORE UPDATE ON team_modes
BEGIN
    SELECT RAISE(ABORT, 'team_modes is append-only');
END;

CREATE TRIGGER team_modes_no_delete BEFORE DELETE ON team_modes
BEGIN
    SELECT RAISE(ABORT, 'team_modes is append-only');
END;
