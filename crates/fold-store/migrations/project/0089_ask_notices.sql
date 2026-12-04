-- fold's one notice to a reviewer whose ask to the humans had no human answer for 30 minutes: `ask_id` is the ask and `notice_id` the message from fold that told the reviewer it may ask the review lead. An ask gets one notice ever, also when it reopens later.
CREATE TABLE message_ask_notices (
    id INTEGER PRIMARY KEY,
    ask_id INTEGER NOT NULL UNIQUE REFERENCES messages (id),
    notice_id INTEGER NOT NULL UNIQUE REFERENCES messages (id),
    created_at INTEGER NOT NULL
);

CREATE TRIGGER message_ask_notices_no_update BEFORE UPDATE ON message_ask_notices
BEGIN
    SELECT RAISE(ABORT, 'message_ask_notices is append-only');
END;

CREATE TRIGGER message_ask_notices_no_delete BEFORE DELETE ON message_ask_notices
BEGIN
    SELECT RAISE(ABORT, 'message_ask_notices is append-only');
END;
