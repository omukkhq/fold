-- The sender marks a message that needs no reply. A message to the main agent with the mark reaches it in the digest of notices that need no action instead of as its own notice. Existing messages take 0; the append-only triggers on messages stay as they are.
ALTER TABLE messages ADD COLUMN no_reply INTEGER NOT NULL DEFAULT 0 CONSTRAINT messages_no_reply_values CHECK (no_reply IN (0, 1));
