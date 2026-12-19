-- The files or folders a task is expected to change, as its planner gave them. A start compares them with the live assignments and warns of an overlap; they never order, block or lock work. A path is relative to the project root, '/'-separated, without a leading or trailing '/', and a folder covers every path inside it. The planner can replace them, so the rows are not append-only, and they go with their task.
CREATE TABLE task_expected_paths (
    task_id INTEGER NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    position INTEGER NOT NULL CONSTRAINT task_expected_paths_position_range CHECK (position BETWEEN 1 AND 20),
    path TEXT NOT NULL CONSTRAINT task_expected_paths_path_valid CHECK (
        length(CAST(path AS BLOB)) BETWEEN 1 AND 200
        AND path NOT GLOB '/*' AND path NOT GLOB '*/' AND instr(path, '//') = 0 AND instr(path, char(0)) = 0
    ),
    PRIMARY KEY (task_id, position),
    UNIQUE (task_id, path)
);
