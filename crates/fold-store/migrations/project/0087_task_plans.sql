-- A task plan by name: a draft whose tasks live only in the `task_plan_draft_*` tables, so no worker sees them, and after publication the record of the plan with the user's approval. A discarded draft is deleted, so the name stays unique across drafts and records.
CREATE TABLE task_plans (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE CONSTRAINT task_plans_name_single_line CHECK (
        trim(name) <> '' AND instr(name, char(10)) = 0 AND instr(name, char(13)) = 0
    ),
    author_agent_id INTEGER REFERENCES agents (id),
    author_human TEXT CONSTRAINT task_plans_author_human_present CHECK (author_human <> ''),
    summary TEXT,
    approval TEXT,
    approved_at INTEGER,
    state TEXT NOT NULL DEFAULT 'drafting'
        CONSTRAINT task_plans_state_values CHECK (state IN ('drafting', 'published')),
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    published_at INTEGER,
    CONSTRAINT task_plans_exactly_one_author CHECK ((author_agent_id IS NULL) <> (author_human IS NULL)),
    CONSTRAINT task_plans_approval_with_time CHECK ((approval IS NULL) = (approved_at IS NULL)),
    CONSTRAINT task_plans_published_record CHECK (
        (state = 'published') = (published_at IS NOT NULL)
        AND (state = 'drafting' OR (summary IS NOT NULL AND approval IS NOT NULL))
    )
);

CREATE INDEX task_plans_author_agent ON task_plans (author_agent_id);

-- A planned task of a draft. `key` is local to the draft and other tasks of the draft name it; a reference to an existing task is its public number without a foreign key, so a draft never pins a task, and the whole-draft check finds a missing one at publication.
CREATE TABLE task_plan_draft_tasks (
    id INTEGER PRIMARY KEY,
    plan_id INTEGER NOT NULL REFERENCES task_plans (id),
    key TEXT NOT NULL CONSTRAINT task_plan_draft_tasks_key_present CHECK (key <> ''),
    position INTEGER NOT NULL CONSTRAINT task_plan_draft_tasks_position_positive CHECK (position >= 1),
    title TEXT NOT NULL CONSTRAINT task_plan_draft_tasks_title_single_line CHECK (
        trim(title) <> '' AND instr(title, char(10)) = 0 AND instr(title, char(13)) = 0
    ),
    description TEXT NOT NULL,
    kind TEXT NOT NULL
        CONSTRAINT task_plan_draft_tasks_kind_values CHECK (kind IN ('proposal', 'no_proposal', 'human')),
    parent_key TEXT CONSTRAINT task_plan_draft_tasks_parent_key_present CHECK (parent_key <> ''),
    parent_task_number INTEGER CONSTRAINT task_plan_draft_tasks_parent_task_positive CHECK (parent_task_number >= 1),
    human_review INTEGER NOT NULL DEFAULT 0
        CONSTRAINT task_plan_draft_tasks_human_review_flag CHECK (human_review IN (0, 1)),
    human_reviewer TEXT,
    human_review_reason TEXT,
    hold_reason TEXT,
    main_approves INTEGER NOT NULL DEFAULT 0
        CONSTRAINT task_plan_draft_tasks_main_approves_flag CHECK (main_approves IN (0, 1)),
    created_at INTEGER NOT NULL,
    CONSTRAINT task_plan_draft_tasks_one_parent CHECK (parent_key IS NULL OR parent_task_number IS NULL),
    CONSTRAINT task_plan_draft_tasks_review_reason CHECK ((human_review = 1) = (human_review_reason IS NOT NULL)),
    CONSTRAINT task_plan_draft_tasks_reviewer_with_mark CHECK (human_review = 1 OR human_reviewer IS NULL),
    UNIQUE (plan_id, key),
    UNIQUE (plan_id, position)
);

-- What a planned task needs, in the order given: a key of the same draft or the public number of an existing task.
CREATE TABLE task_plan_draft_needs (
    id INTEGER PRIMARY KEY,
    draft_task_id INTEGER NOT NULL REFERENCES task_plan_draft_tasks (id),
    position INTEGER NOT NULL CONSTRAINT task_plan_draft_needs_position_positive CHECK (position >= 1),
    needs_key TEXT CONSTRAINT task_plan_draft_needs_key_present CHECK (needs_key <> ''),
    needs_task_number INTEGER CONSTRAINT task_plan_draft_needs_task_positive CHECK (needs_task_number >= 1),
    CONSTRAINT task_plan_draft_needs_exactly_one CHECK ((needs_key IS NULL) <> (needs_task_number IS NULL)),
    UNIQUE (draft_task_id, position)
);

-- Labels by name, so a draft can name a label that is created before publication; the whole-draft check refuses one that is still missing.
CREATE TABLE task_plan_draft_labels (
    id INTEGER PRIMARY KEY,
    draft_task_id INTEGER NOT NULL REFERENCES task_plan_draft_tasks (id),
    position INTEGER NOT NULL CONSTRAINT task_plan_draft_labels_position_positive CHECK (position >= 1),
    label TEXT NOT NULL CONSTRAINT task_plan_draft_labels_label_present CHECK (label <> ''),
    UNIQUE (draft_task_id, position)
);

CREATE TABLE task_plan_draft_checklist_items (
    id INTEGER PRIMARY KEY,
    draft_task_id INTEGER NOT NULL REFERENCES task_plan_draft_tasks (id),
    position INTEGER NOT NULL CONSTRAINT task_plan_draft_checklist_items_position_positive CHECK (position >= 1),
    text TEXT NOT NULL,
    checklist TEXT,
    UNIQUE (draft_task_id, position)
);

-- The tasks a published plan created, by key. A task is stored by its public number without a foreign key, so `delete_task` stays free; numbers are never used again, so the link of a deleted task stays a correct record, and readers skip it.
CREATE TABLE task_plan_tasks (
    id INTEGER PRIMARY KEY,
    plan_id INTEGER NOT NULL REFERENCES task_plans (id),
    task_number INTEGER NOT NULL CONSTRAINT task_plan_tasks_task_positive CHECK (task_number >= 1),
    key TEXT NOT NULL CONSTRAINT task_plan_tasks_key_present CHECK (key <> ''),
    created_at INTEGER NOT NULL,
    UNIQUE (plan_id, task_number),
    UNIQUE (plan_id, key)
);

-- A task comes from at most one plan.
CREATE UNIQUE INDEX task_plan_tasks_task ON task_plan_tasks (task_number);

CREATE TRIGGER task_plan_tasks_no_update BEFORE UPDATE ON task_plan_tasks
BEGIN
    SELECT RAISE(ABORT, 'task_plan_tasks is append-only');
END;

CREATE TRIGGER task_plan_tasks_no_delete BEFORE DELETE ON task_plan_tasks
BEGIN
    SELECT RAISE(ABORT, 'task_plan_tasks is append-only');
END;
