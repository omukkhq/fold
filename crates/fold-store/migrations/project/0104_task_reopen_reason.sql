-- A Done code task reopens too, so `task_reopens_human_kind` goes. The reason of a reopen is three real columns: the defect, how it was found and the evidence. `ALTER TABLE ... ADD COLUMN` fires no `UPDATE` trigger, so the append-only triggers of the table stay as they are.
DROP TRIGGER task_reopens_human_kind;

ALTER TABLE task_reopens ADD COLUMN defect TEXT CONSTRAINT task_reopens_defect_present CHECK (trim(defect) <> '');

ALTER TABLE task_reopens ADD COLUMN how_found TEXT CONSTRAINT task_reopens_how_found_present CHECK (trim(how_found) <> '');

ALTER TABLE task_reopens ADD COLUMN evidence TEXT CONSTRAINT task_reopens_evidence_present CHECK (trim(evidence) <> '');

-- The reason is whole or absent, never a part of it.
CREATE TRIGGER task_reopens_reason_whole BEFORE INSERT ON task_reopens
WHEN (NEW.defect IS NULL) <> (NEW.how_found IS NULL) OR (NEW.defect IS NULL) <> (NEW.evidence IS NULL)
BEGIN
    SELECT RAISE(ABORT, 'task_reopens_reason_whole');
END;

-- A reopen of a code task, the work of an integration, always has its reason. A human task has none: a person marked it Done by mistake.
CREATE TRIGGER task_reopens_code_reason BEFORE INSERT ON task_reopens
WHEN NEW.defect IS NULL AND (SELECT kind FROM tasks WHERE id = NEW.task_id) IS NOT 'human'
BEGIN
    SELECT RAISE(ABORT, 'task_reopens_code_reason');
END;
