-- An ask can be answered more than once: a reopen makes an answered or closed ask wait again and sets aside its earlier closures, answers and human replies. Each closure and each answer belongs to the answer round it was given in, the number of reopens of its ask at that time, and only the rows of the newest round count. `message_ask_closures` and `message_answers` are rebuilt with their own id, their `round` and the relay of the user's answer: when the main agent answers or closes an ask for the user, `relayed_by` is the main agent as events name it and `user_words` holds the user's quoted words; both are NULL when a human or the asking agent gives them. Every row is copied as it is, into round 0. The views and the triggers that read the tables are dropped first and made again after the rename, with the tables' own triggers.
DROP VIEW open_human_questions;

DROP TRIGGER message_answers_open_only;

-- `after_number` is the number of the newest message of the ask's thread when it reopened: a human's message up to it is no reply to the new round.
CREATE TABLE message_ask_reopens (
    id INTEGER PRIMARY KEY,
    message_id INTEGER NOT NULL REFERENCES messages (id),
    reopened_by TEXT NOT NULL CONSTRAINT message_ask_reopens_reopened_by_present CHECK (reopened_by <> ''),
    after_number INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX message_ask_reopens_message ON message_ask_reopens (message_id);

CREATE TRIGGER message_ask_reopens_no_update BEFORE UPDATE ON message_ask_reopens
BEGIN
    SELECT RAISE(ABORT, 'message_ask_reopens is append-only');
END;

CREATE TRIGGER message_ask_reopens_no_delete BEFORE DELETE ON message_ask_reopens
BEGIN
    SELECT RAISE(ABORT, 'message_ask_reopens is append-only');
END;

-- An `AskUserQuestion` message is answered through its tool and never reopens.
CREATE TRIGGER message_ask_reopens_not_worker_question BEFORE INSERT ON message_ask_reopens
WHEN EXISTS (SELECT 1 FROM worker_question_messages WHERE message_id = NEW.message_id)
BEGIN
    SELECT RAISE(ABORT, 'message_ask_reopens_not_worker_question');
END;

CREATE TABLE message_ask_closures_new (
    id INTEGER PRIMARY KEY,
    message_id INTEGER NOT NULL REFERENCES messages (id),
    round INTEGER NOT NULL DEFAULT 0 CONSTRAINT message_ask_closures_round_range CHECK (round >= 0),
    reason TEXT NOT NULL CONSTRAINT message_ask_closures_reason_values CHECK (reason IN ('answered_elsewhere', 'dismissed')),
    closed_by TEXT NOT NULL CONSTRAINT message_ask_closures_closed_by_present CHECK (closed_by <> ''),
    relayed_by TEXT CONSTRAINT message_ask_closures_relayed_by_present CHECK (relayed_by IS NULL OR relayed_by <> ''),
    user_words TEXT CONSTRAINT message_ask_closures_user_words_present CHECK (user_words IS NULL OR trim(user_words) <> ''),
    created_at INTEGER NOT NULL,
    CONSTRAINT message_ask_closures_relay_has_words CHECK ((relayed_by IS NULL) = (user_words IS NULL))
);

INSERT INTO message_ask_closures_new (message_id, round, reason, closed_by, created_at)
SELECT message_id, 0, reason, closed_by, created_at FROM message_ask_closures ORDER BY created_at, message_id;

DROP TABLE message_ask_closures;

ALTER TABLE message_ask_closures_new RENAME TO message_ask_closures;

CREATE INDEX message_ask_closures_message ON message_ask_closures (message_id);

CREATE TRIGGER message_ask_closures_no_update BEFORE UPDATE ON message_ask_closures
BEGIN
    SELECT RAISE(ABORT, 'message_ask_closures is append-only');
END;

CREATE TRIGGER message_ask_closures_no_delete BEFORE DELETE ON message_ask_closures
BEGIN
    SELECT RAISE(ABORT, 'message_ask_closures is append-only');
END;

CREATE TRIGGER message_ask_closures_not_worker_question BEFORE INSERT ON message_ask_closures
WHEN EXISTS (SELECT 1 FROM worker_question_messages WHERE message_id = NEW.message_id)
BEGIN
    SELECT RAISE(ABORT, 'message_ask_closures_not_worker_question');
END;

CREATE TRIGGER message_ask_closures_current_round BEFORE INSERT ON message_ask_closures
WHEN NEW.round <> (SELECT COUNT(*) FROM message_ask_reopens o WHERE o.message_id = NEW.message_id)
BEGIN
    SELECT RAISE(ABORT, 'message_ask_closures_current_round');
END;

-- The answers to an ask, one row per question in the order of the set, all written with the one reply that carries them: a human's, or the main agent's with the answers the user gave it. A single question with choices and a marked ask are sets of one, so their answer is question 1. Each question of an ask has one answer in each round.
CREATE TABLE message_answers_new (
    id INTEGER PRIMARY KEY,
    reply_id INTEGER NOT NULL REFERENCES messages (id),
    ask_id INTEGER NOT NULL REFERENCES messages (id),
    round INTEGER NOT NULL DEFAULT 0 CONSTRAINT message_answers_round_range CHECK (round >= 0),
    question INTEGER NOT NULL CONSTRAINT message_answers_question_range CHECK (question BETWEEN 1 AND 4),
    answer TEXT NOT NULL CONSTRAINT message_answers_answer_present CHECK (trim(answer) <> ''),
    relayed_by TEXT CONSTRAINT message_answers_relayed_by_present CHECK (relayed_by IS NULL OR relayed_by <> ''),
    user_words TEXT CONSTRAINT message_answers_user_words_present CHECK (user_words IS NULL OR trim(user_words) <> ''),
    CONSTRAINT message_answers_relay_has_words CHECK ((relayed_by IS NULL) = (user_words IS NULL)),
    CONSTRAINT message_answers_reply_question UNIQUE (reply_id, question),
    CONSTRAINT message_answers_once UNIQUE (ask_id, round, question)
);

INSERT INTO message_answers_new (reply_id, ask_id, round, question, answer)
SELECT reply_id, ask_id, 0, question, answer FROM message_answers ORDER BY reply_id, question;

DROP TABLE message_answers;

ALTER TABLE message_answers_new RENAME TO message_answers;

CREATE INDEX message_answers_ask ON message_answers (ask_id);

CREATE TRIGGER message_answers_no_update BEFORE UPDATE ON message_answers
BEGIN
    SELECT RAISE(ABORT, 'message_answers is append-only');
END;

CREATE TRIGGER message_answers_no_delete BEFORE DELETE ON message_answers
BEGIN
    SELECT RAISE(ABORT, 'message_answers is append-only');
END;

-- The reply is a later message in the ask's thread, after its newest reopen, from a human or from a worker of the agent tagged `main`, and it answers one ask only.
CREATE TRIGGER message_answers_reply_in_thread BEFORE INSERT ON message_answers
WHEN NOT EXISTS (
    SELECT 1 FROM messages r JOIN messages a ON a.id = NEW.ask_id
    WHERE r.id = NEW.reply_id AND r.thread_id = a.thread_id AND r.number > a.number
        AND r.number > COALESCE((SELECT MAX(o.after_number) FROM message_ask_reopens o WHERE o.message_id = a.id), 0)
        AND (
            r.sender_kind = 'human'
            OR EXISTS (
                SELECT 1 FROM workers w JOIN agent_tags t ON t.agent_id = w.agent_id
                WHERE w.id = r.sender_worker_id AND t.tag = 'main'
            )
        )
)
    OR EXISTS (SELECT 1 FROM message_answers x WHERE x.reply_id = NEW.reply_id AND x.ask_id <> NEW.ask_id)
BEGIN
    SELECT RAISE(ABORT, 'message_answers_reply_in_thread');
END;

CREATE TRIGGER message_answers_current_round BEFORE INSERT ON message_answers
WHEN NEW.round <> (SELECT COUNT(*) FROM message_ask_reopens o WHERE o.message_id = NEW.ask_id)
BEGIN
    SELECT RAISE(ABORT, 'message_answers_current_round');
END;

-- An ask marked answered takes no answers until it reopens.
CREATE TRIGGER message_answers_open_only BEFORE INSERT ON message_answers
WHEN EXISTS (SELECT 1 FROM message_ask_closures x WHERE x.message_id = NEW.ask_id AND x.round = NEW.round)
BEGIN
    SELECT RAISE(ABORT, 'message_answers_open_only');
END;

-- An answer names a question the ask has: one of a set's questions, or question 1 of any other ask.
CREATE TRIGGER message_answers_question_of_ask BEFORE INSERT ON message_answers
WHEN NEW.question > 1
    AND NOT EXISTS (SELECT 1 FROM message_questions q WHERE q.message_id = NEW.ask_id AND q.position = NEW.question)
BEGIN
    SELECT RAISE(ABORT, 'message_answers_question_of_ask');
END;

-- Every ask from a worker to a human, open or not: a message marked as an ask, a question with choices, a question set or an `AskUserQuestion` message, addressed to a human or `humans`. `round` is its current answer round, the number of its reopens, and `after_number` the message number after which a human's message can answer that round: the ask's own number, or the thread's newest message at the newest reopen.
CREATE VIEW human_asks AS
SELECT m.id, m.number, m.thread_id, m.task_id,
    (SELECT COUNT(*) FROM message_ask_reopens o WHERE o.message_id = m.id) AS round,
    COALESCE((SELECT MAX(o.after_number) FROM message_ask_reopens o WHERE o.message_id = m.id), m.number) AS after_number
FROM messages m
WHERE m.sender_kind = 'worker'
    AND (
        m.asks_human = 1
        OR EXISTS (SELECT 1 FROM message_choices c WHERE c.message_id = m.id)
        OR EXISTS (SELECT 1 FROM message_questions s WHERE s.message_id = m.id)
        OR EXISTS (SELECT 1 FROM worker_question_messages q WHERE q.message_id = m.id)
    )
    AND EXISTS (
        SELECT 1 FROM message_recipients r
        WHERE r.message_id = m.id AND r.addressed_as IN ('human', 'humans')
    );

-- The asks from a worker to a human that still wait: no answers and no closure in the current round. A question set waits until its answers or its closure, whatever else the thread holds. Any other ask also ends with a message from a human in its thread after the ask and after its newest reopen, unless that message answers another ask of the thread. The board's question mark, Needs you and the Messages count all read it.
CREATE VIEW open_human_questions AS
SELECT k.id, k.number, k.thread_id, k.task_id
FROM human_asks k
WHERE NOT EXISTS (SELECT 1 FROM message_answers a WHERE a.ask_id = k.id AND a.round = k.round)
    AND (
        EXISTS (SELECT 1 FROM message_questions s WHERE s.message_id = k.id)
        OR NOT EXISTS (
            SELECT 1 FROM messages later
            WHERE later.thread_id = k.thread_id AND later.number > k.after_number AND later.sender_kind = 'human'
                AND NOT EXISTS (SELECT 1 FROM message_answers o WHERE o.reply_id = later.id AND o.ask_id <> k.id)
        )
    )
    AND NOT EXISTS (SELECT 1 FROM message_ask_closures x WHERE x.message_id = k.id AND x.round = k.round);

CREATE TRIGGER message_ask_closures_open_only BEFORE INSERT ON message_ask_closures
WHEN NOT EXISTS (SELECT 1 FROM open_human_questions WHERE id = NEW.message_id)
BEGIN
    SELECT RAISE(ABORT, 'message_ask_closures_open_only');
END;

-- Only an ask to a human that no longer waits reopens.
CREATE TRIGGER message_ask_reopens_answered_only BEFORE INSERT ON message_ask_reopens
WHEN NOT EXISTS (SELECT 1 FROM human_asks WHERE id = NEW.message_id)
    OR EXISTS (SELECT 1 FROM open_human_questions WHERE id = NEW.message_id)
BEGIN
    SELECT RAISE(ABORT, 'message_ask_reopens_answered_only');
END;
