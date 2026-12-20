-- A direct send is an ordinary, immutable message. The receipt also identifies
-- a conversation: its first message has a receipt, unlike task feedback.
CREATE TABLE main_conversations (
    human TEXT NOT NULL,
    submission_id TEXT NOT NULL CHECK (
        length(submission_id) BETWEEN 1 AND 128
        AND submission_id NOT GLOB '*[^a-zA-Z0-9._:-]*'
    ),
    message_number INTEGER NOT NULL PRIMARY KEY REFERENCES messages(number),
    UNIQUE (human, submission_id)
) STRICT;

CREATE TRIGGER main_conversations_valid BEFORE INSERT ON main_conversations
WHEN NOT EXISTS (
    SELECT 1 FROM messages m
    JOIN message_recipients r ON r.message_id = m.id
    JOIN workers w ON w.id = r.worker_id
    JOIN agent_tags t ON t.agent_id = w.agent_id AND t.tag = 'main'
    WHERE m.number = NEW.message_number
      AND m.sender_human = NEW.human AND m.sender_kind = 'human'
      AND m.task_id IS NULL AND m.request_id IS NULL AND m.proposal_id IS NULL
      AND w.parent_worker_id IS NULL AND r.addressed_as = 'agent'
      AND ((m.reply_to IS NULL AND m.thread_id = m.number) OR EXISTS (
          SELECT 1 FROM main_conversations root
          JOIN messages parent ON parent.thread_id = root.message_number
          WHERE root.message_number = m.thread_id AND parent.number = m.reply_to
      ))
)
BEGIN
    SELECT RAISE(ABORT, 'main_conversations_invalid_message');
END;

CREATE TRIGGER main_conversations_no_update BEFORE UPDATE ON main_conversations
BEGIN
    SELECT RAISE(ABORT, 'main_conversations is append-only');
END;
CREATE TRIGGER main_conversations_no_delete BEFORE DELETE ON main_conversations
BEGIN
    SELECT RAISE(ABORT, 'main_conversations is append-only');
END;

-- Reading a turn, including via a push or get_thread, never discharges it.
-- Only a reply from its actual recipient to the person settles that send.
CREATE INDEX messages_reply_by_worker ON messages(reply_to, sender_worker_id)
    WHERE reply_to IS NOT NULL;
CREATE VIEW pending_main_messages AS
SELECT m.number, m.thread_id, c.human, w.agent_id
FROM main_conversations c
JOIN messages m ON m.number = c.message_number
JOIN message_recipients r ON r.message_id = m.id
JOIN workers w ON w.id = r.worker_id
WHERE NOT EXISTS (
    SELECT 1 FROM messages reply
    JOIN message_recipients dest ON dest.message_id = reply.id
    WHERE reply.reply_to = m.number AND reply.thread_id = m.thread_id
      AND reply.sender_worker_id = r.worker_id AND dest.human = c.human
);
